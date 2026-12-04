//! The perimeter layer (spec 16 §2.3, normative): our own checks in front of the MCP server, independent of the
//! SDK's defaults. Checks run in order and the first failure answers:
//!
//! | # | check | failure |
//! |---|---|---|
//! | 1 | path is exactly `/mcp` | 404, empty body |
//! | 2 | method is `POST` | 405, `Allow: POST`, empty body |
//! | 3 | `Host` is `127.0.0.1:<port>` or `localhost:<port>` (ASCII case-insensitive, exact port) | 403, JSON-RPC −32600 `forbidden host`, no id |
//! | 4 | `Origin` absent, or byte-equal to an entry of `mcp.allowed_origins` | 403, JSON-RPC −32600 `forbidden origin`, no id |
//! | 5 | `Authorization: Bearer <token>` verifies: the canary registry, then [`AuthCache`] | 401 `WWW-Authenticate: Bearer error="invalid_token"`, empty body; 503 when the credential store is unreachable |
//! | 6 | `Content-Type` media type is `application/json` | 415, empty body |
//! | 7 | body ≤ `mcp.max_request_size`, read with a hard limit | 413, empty body |
//! | 8 | body is one JSON value, not an array (batch) | 400, JSON-RPC −32600 `batching is not supported`, no id |
//! | 9 | body is valid JSON | 400, JSON-RPC −32700, no id |
//! | 10 | a notification or a response (no `method` with `id`) | 202, empty body; `notifications/cancelled` is acted on first |
//! | 11 | otherwise | parse [`RequestMeta`]; a `Legacy` request gets 400, JSON-RPC −32600 `unsupported MCP-Protocol-Version` until M2b; a `Modern` one is forwarded with [`AuthContext`], [`RequestMeta`] and its [`RequestInstance`] in the extensions |
//!
//! Every response carries `Cache-Control: no-store`; an SSE response also `X-Accel-Buffering: no`. The perimeter
//! never sets `Mcp-Session-Id` and removes it from the inner service's responses; an inbound `Mcp-Session-Id` is
//! ignored (removed before forwarding), and so is the `Authorization` header, whose result travels as the
//! [`AuthContext`]. Rejections log a reason code only, never a header or a body.

use crate::auth::{AuthCache, AuthContext, AuthError, Principal, TokenKey};
use crate::canary::{CanaryCheck, McpCanaryTokens};
use crate::config::McpConfig;
use crate::guard::{DisconnectGuard, InflightHooks, RequestInstance, guard_body};
use crate::sdk::{Era, JsonRpcId, McpService, RequestMeta};
use axum::body::{Body, Bytes};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, Request, Response, StatusCode, Uri};
use daromadar_types::dispatch::{TurnCredentials, hash_presented};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use std::convert::Infallible;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use tower::{Service, ServiceExt as _};

#[cfg(test)]
mod tests;

/// The one MCP path (spec 16 §2.1); not configurable.
pub const MCP_PATH: &str = "/mcp";
/// The protocol revision of the modern era (spec 16 §3.3).
pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
/// The `_meta` key that marks a modern request (spec 16 §3.1).
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";

const MCP_PROTOCOL_VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");
const MCP_SESSION_ID: HeaderName = HeaderName::from_static("mcp-session-id");
const X_ACCEL_BUFFERING: HeaderName = HeaderName::from_static("x-accel-buffering");
const WWW_AUTHENTICATE_VALUE: &str = "Bearer error=\"invalid_token\"";
const EVENT_STREAM: &str = "text/event-stream";

/// JSON-RPC error codes the perimeter answers with.
const INVALID_REQUEST: i64 = -32600;
const PARSE_ERROR: i64 = -32700;

/// The listener-specific settings of the perimeter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerimeterConfig {
    /// The bound port, compared with the `Host` header.
    pub port: u16,
    /// `mcp.allowed_origins`.
    pub allowed_origins: Vec<String>,
    /// `mcp.max_request_size` in bytes.
    pub max_request_size: u64,
}

impl PerimeterConfig {
    /// The settings for a listener bound to `port`.
    pub fn new(cfg: &McpConfig, port: u16) -> Self {
        Self {
            port,
            allowed_origins: cfg.allowed_origins.clone(),
            max_request_size: cfg.max_request_size.bytes(),
        }
    }
}

/// What the perimeter verifies bearers with and reports to.
#[derive(Clone)]
pub struct PerimeterParts {
    /// The positive-lookup cache.
    pub auth: Arc<AuthCache>,
    /// The runtime's token lookup.
    pub credentials: Arc<dyn TurnCredentials>,
    /// The canary bearer registry, asked first.
    pub canary: Arc<McpCanaryTokens>,
    /// The in-flight call registry: `notifications/cancelled` and disconnects.
    pub inflight: Arc<dyn InflightHooks>,
}

impl fmt::Debug for PerimeterParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PerimeterParts").finish_non_exhaustive()
    }
}

/// The router the listener serves: every path goes through the perimeter, which answers 404 for all but `/mcp`
/// and forwards what passes all checks to `inner` (the [`McpServer`](crate::McpServer)'s service).
pub fn router(cfg: PerimeterConfig, parts: PerimeterParts, inner: McpService) -> axum::Router {
    let state = PerimeterState {
        hosts: [
            format!("127.0.0.1:{}", cfg.port),
            format!("localhost:{}", cfg.port),
        ],
        allowed_origins: cfg.allowed_origins,
        max_request_size: cfg.max_request_size,
        parts,
        next_instance: AtomicU64::new(1),
    };
    axum::Router::new().fallback_service(Perimeter {
        state: Arc::new(state),
        inner: Arc::new(Mutex::new(inner)),
    })
}

struct PerimeterState {
    hosts: [String; 2],
    allowed_origins: Vec<String>,
    max_request_size: u64,
    parts: PerimeterParts,
    next_instance: AtomicU64,
}

/// The perimeter as a service. The inner `BoxCloneService` is not `Sync`, so it sits behind a mutex and is cloned
/// per request; the lock is never held across an await.
#[derive(Clone)]
struct Perimeter {
    state: Arc<PerimeterState>,
    inner: Arc<Mutex<McpService>>,
}

impl Service<Request<Body>> for Perimeter {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<'static, Result<Response<Body>, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        let state = self.state.clone();
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Box::pin(async move { Ok(finish(handle(&state, inner, req).await)) })
    }
}

/// Why the perimeter answered itself. The code is what gets logged.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Refusal {
    Path,
    Method,
    Host,
    Origin,
    Auth,
    AuthStore,
    ContentType,
    Size,
    Batch,
    Json,
    InvalidRequest,
}

impl Refusal {
    fn code(self) -> &'static str {
        match self {
            Refusal::Path => "path",
            Refusal::Method => "method",
            Refusal::Host => "host",
            Refusal::Origin => "origin",
            Refusal::Auth => "auth",
            Refusal::AuthStore => "auth_store",
            Refusal::ContentType => "content_type",
            Refusal::Size => "size",
            Refusal::Batch => "batch",
            Refusal::Json => "json",
            Refusal::InvalidRequest => "invalid_request",
        }
    }

    fn response(self) -> Response<Body> {
        if self == Refusal::AuthStore {
            tracing::warn!(reason = self.code(), "mcp request refused");
        } else {
            tracing::debug!(reason = self.code(), "mcp request refused");
        }
        match self {
            Refusal::Path => empty(StatusCode::NOT_FOUND),
            Refusal::Method => {
                let mut resp = empty(StatusCode::METHOD_NOT_ALLOWED);
                resp.headers_mut()
                    .insert(header::ALLOW, HeaderValue::from_static("POST"));
                resp
            }
            Refusal::Host => jsonrpc_error(
                StatusCode::FORBIDDEN,
                None,
                INVALID_REQUEST,
                "forbidden host",
            ),
            Refusal::Origin => jsonrpc_error(
                StatusCode::FORBIDDEN,
                None,
                INVALID_REQUEST,
                "forbidden origin",
            ),
            Refusal::Auth => {
                let mut resp = empty(StatusCode::UNAUTHORIZED);
                resp.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static(WWW_AUTHENTICATE_VALUE),
                );
                resp
            }
            Refusal::AuthStore => empty(StatusCode::SERVICE_UNAVAILABLE),
            Refusal::ContentType => empty(StatusCode::UNSUPPORTED_MEDIA_TYPE),
            Refusal::Size => empty(StatusCode::PAYLOAD_TOO_LARGE),
            Refusal::Batch => jsonrpc_error(
                StatusCode::BAD_REQUEST,
                None,
                INVALID_REQUEST,
                "batching is not supported",
            ),
            Refusal::Json => {
                jsonrpc_error(StatusCode::BAD_REQUEST, None, PARSE_ERROR, "parse error")
            }
            Refusal::InvalidRequest => jsonrpc_error(
                StatusCode::BAD_REQUEST,
                None,
                INVALID_REQUEST,
                "invalid request",
            ),
        }
    }
}

async fn handle(state: &PerimeterState, inner: McpService, req: Request<Body>) -> Response<Body> {
    // 1, 2
    if req.uri().path() != MCP_PATH {
        return Refusal::Path.response();
    }
    if req.method() != Method::POST {
        return Refusal::Method.response();
    }
    // 3, 4
    if !state.host_ok(req.headers(), req.uri()) {
        return Refusal::Host.response();
    }
    if !state.origin_ok(req.headers()) {
        return Refusal::Origin.response();
    }
    // 5
    let auth = match state.authenticate(req.headers()).await {
        Ok(auth) => auth,
        Err(AuthError::Store) => return Refusal::AuthStore.response(),
        Err(_) => return Refusal::Auth.response(),
    };
    // 6
    if !content_type_is_json(req.headers()) {
        return Refusal::ContentType.response();
    }
    // 7
    let (mut parts, body) = req.into_parts();
    let bytes = match read_limited(&parts.headers, body, state.max_request_size).await {
        Ok(bytes) => bytes,
        Err(BodyError::TooLarge) => return Refusal::Size.response(),
        Err(BodyError::Broken) => return Refusal::Json.response(),
    };
    // 8, 9
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[') {
        return Refusal::Batch.response();
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Refusal::Json.response();
    };
    // 10
    let is_request = value
        .as_object()
        .is_some_and(|o| o.contains_key("method") && o.contains_key("id"));
    if !is_request {
        state.notification(&auth, &value);
        return empty(StatusCode::ACCEPTED);
    }
    // 11
    let Some(meta) = request_meta(&parts.headers, &value) else {
        return Refusal::InvalidRequest.response();
    };
    if meta.era == Era::Legacy {
        tracing::debug!(reason = "legacy_era", "mcp request refused");
        return jsonrpc_error(
            StatusCode::BAD_REQUEST,
            Some(&meta.id),
            INVALID_REQUEST,
            "unsupported MCP-Protocol-Version",
        );
    }
    let instance = RequestInstance(state.next_instance.fetch_add(1, Ordering::Relaxed));
    parts.headers.remove(header::AUTHORIZATION);
    parts.headers.remove(MCP_SESSION_ID);
    let era = meta.era;
    parts.extensions.insert(auth);
    parts.extensions.insert(meta);
    parts.extensions.insert(instance);
    let req = Request::from_parts(parts, Body::from(bytes));

    let guard = DisconnectGuard::new(state.parts.inflight.clone(), instance, era);
    let resp = match inner.oneshot(req).await {
        Ok(resp) => resp,
        Err(never) => match never {},
    };
    if is_event_stream(resp.headers()) {
        let (parts, body) = resp.into_parts();
        Response::from_parts(parts, guard_body(body, guard))
    } else {
        guard.disarm();
        resp
    }
}

impl PerimeterState {
    /// Check 3: exactly one `Host` header naming this listener; an absolute-form request target must name it too.
    fn host_ok(&self, headers: &HeaderMap, uri: &Uri) -> bool {
        let Some(host) = single(headers, &header::HOST).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let allowed = |h: &str| self.hosts.iter().any(|ok| ok.eq_ignore_ascii_case(h));
        allowed(host) && uri.authority().is_none_or(|a| allowed(a.as_str()))
    }

    /// Check 4: no `Origin` header, or exactly one that is byte-equal to an allowed origin.
    fn origin_ok(&self, headers: &HeaderMap) -> bool {
        let mut origins = headers.get_all(header::ORIGIN).iter();
        match (origins.next(), origins.next()) {
            (None, _) => true,
            (Some(origin), None) => self
                .allowed_origins
                .iter()
                .any(|ok| ok.as_bytes() == origin.as_bytes()),
            (Some(_), Some(_)) => false,
        }
    }

    /// Check 5: the canary registry first (a live or an ended canary bearer never reaches the cache or the
    /// runtime's lookup), then the cache and the runtime's lookup.
    async fn authenticate(&self, headers: &HeaderMap) -> Result<AuthContext, AuthError> {
        let hash = bearer(headers)
            .and_then(hash_presented)
            .ok_or(AuthError::Invalid)?;
        match self.parts.canary.verify(&hash) {
            CanaryCheck::Live(provider) => {
                return Ok(AuthContext {
                    principal: Principal::Canary(provider),
                    token_key: TokenKey::of(&hash),
                });
            }
            CanaryCheck::Retired => return Err(AuthError::Invalid),
            CanaryCheck::Unknown => {}
        }
        self.parts
            .auth
            .verify_hash(&hash, &*self.parts.credentials)
            .await
    }

    /// Check 10: `notifications/cancelled {requestId}` cancels every live entry under this bearer and id; every
    /// other notification and every response is ignored.
    fn notification(&self, auth: &AuthContext, value: &serde_json::Value) {
        if value.get("method").and_then(|m| m.as_str()) != Some("notifications/cancelled") {
            return;
        }
        let request_id = value
            .get("params")
            .and_then(|p| p.get("requestId"))
            .and_then(JsonRpcId::from_json);
        if let Some(request_id) = request_id {
            self.parts
                .inflight
                .cancel_request(auth.token_key, &request_id);
        }
    }
}

/// The value of a header that is present exactly once.
fn single<'h>(headers: &'h HeaderMap, name: &HeaderName) -> Option<&'h HeaderValue> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => Some(value),
        _ => None,
    }
}

/// `Authorization: Bearer <token>`: one header, the scheme in any case, exactly one space.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = single(headers, &header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, rest) = value.split_at_checked("Bearer".len())?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    rest.strip_prefix(' ')
}

/// Check 6: one `Content-Type` whose media type is `application/json` (parameters allowed).
fn content_type_is_json(headers: &HeaderMap) -> bool {
    single(headers, &header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case(EVENT_STREAM))
}

enum BodyError {
    TooLarge,
    Broken,
}

/// Check 7: refuses a declared length over `limit` before reading, and stops reading as soon as the body passes
/// `limit`.
async fn read_limited(headers: &HeaderMap, body: Body, limit: u64) -> Result<Bytes, BodyError> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > limit) {
        return Err(BodyError::TooLarge);
    }
    let mut stream = body.into_data_stream();
    let mut read = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| BodyError::Broken)?;
        let total = u64::try_from(read.len() + chunk.len()).unwrap_or(u64::MAX);
        if total > limit {
            return Err(BodyError::TooLarge);
        }
        read.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(read))
}

/// Check 11: the era (spec 16 §3.1), the protocol version header, the method and the id. `None` when the method
/// is not a string, the id is not a string or an `i64`, or the protocol version header is repeated or not text.
fn request_meta(headers: &HeaderMap, value: &serde_json::Value) -> Option<RequestMeta> {
    let method = value.get("method")?.as_str()?.to_owned();
    let id = JsonRpcId::from_json(value.get("id")?)?;
    let protocol_version = match headers.get_all(MCP_PROTOCOL_VERSION).iter().count() {
        0 => None,
        1 => Some(
            single(headers, &MCP_PROTOCOL_VERSION)?
                .to_str()
                .ok()?
                .to_owned(),
        ),
        _ => return None,
    };
    let meta_version = value
        .get("params")
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get(META_PROTOCOL_VERSION))
        .is_some();
    let era = if protocol_version.as_deref() == Some(MODERN_PROTOCOL_VERSION) || meta_version {
        Era::Modern
    } else {
        Era::Legacy
    };
    Some(RequestMeta {
        era,
        protocol_version,
        method,
        id,
    })
}

fn empty(status: StatusCode) -> Response<Body> {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = status;
    resp
}

/// A JSON-RPC error body; without `id` when the request has none we can trust.
fn jsonrpc_error(
    status: StatusCode,
    id: Option<&JsonRpcId>,
    code: i64,
    message: &str,
) -> Response<Body> {
    let mut body = serde_json::json!({
        "jsonrpc": "2.0",
        "error": { "code": code, "message": message },
    });
    if let (Some(id), Some(obj)) = (id, body.as_object_mut()) {
        obj.insert("id".to_owned(), id.to_json());
    }
    let mut resp = Response::new(Body::from(body.to_string()));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

/// The headers the perimeter sets on every response.
fn finish(mut resp: Response<Body>) -> Response<Body> {
    let sse = is_event_stream(resp.headers());
    let headers = resp.headers_mut();
    headers.remove(MCP_SESSION_ID);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if sse {
        headers.insert(X_ACCEL_BUFFERING, HeaderValue::from_static("no"));
    }
    resp
}
