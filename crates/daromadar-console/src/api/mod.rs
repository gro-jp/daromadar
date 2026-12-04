//! The `/api/v1` routes of milestone M2 (spec 09 §7.2, spec 11 §3.4) and the router that layers them.
//!
//! Layers, outermost first (spec 09 §4.1): request id and trace, sensitive-header marking, Host guard, security
//! headers, body limit, then the route split: `GET /api/v1/health` is public, every other route needs the
//! bearer layer. Every layer runs after routing, so the trace sees the matched route template.

mod approvals;
mod meta;
mod runs;

use crate::auth::layer::require_bearer;
use crate::http::{headers, host_guard, trace};
use crate::services::ConsoleState;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{get, post};
use tower_http::sensitive_headers::SetSensitiveHeadersLayer;

/// The console router: `/api/v1` at milestone M2 (the HTML pages and SSE streams arrive with `m7-console`).
pub fn router(state: ConsoleState) -> Router {
    let api = Router::new()
        .route("/api/v1/meta", get(meta::meta))
        .route("/api/v1/runs", post(runs::create).get(runs::list))
        .route("/api/v1/runs/{run_id}", get(runs::get))
        .route("/api/v1/runs/{run_id}/transcript", get(runs::transcript))
        .route("/api/v1/runs/{run_id}/tool-calls", get(runs::tool_calls))
        .route("/api/v1/runs/{run_id}/usage", get(runs::usage))
        .route("/api/v1/runs/{run_id}/cancel", post(runs::cancel))
        .route("/api/v1/runs/{run_id}/resume", post(runs::resume))
        .route("/api/v1/runs/{run_id}/answer", post(runs::answer))
        .route("/api/v1/approvals", get(approvals::list))
        .route("/api/v1/approvals/{approval_id}", get(approvals::get))
        .route(
            "/api/v1/approvals/{approval_id}/decision",
            post(approvals::decide),
        )
        .route_layer(from_fn_with_state(state.clone(), require_bearer));
    let port = state.cfg.listen.port();
    Router::new()
        .route("/api/v1/health", get(meta::health))
        .merge(api)
        .fallback(meta::not_found)
        .layer(DefaultBodyLimit::max(state.cfg.max_body_bytes()))
        .layer(from_fn(headers::security_headers))
        .layer(from_fn_with_state(port, host_guard::host_guard))
        .layer(SetSensitiveHeadersLayer::new(headers::sensitive_headers()))
        .layer(from_fn_with_state(state.clone(), trace::request_trace))
        .with_state(state)
}
