//! `GET /api/v1/health` (public) and `GET /api/v1/meta` (spec 09 §7.2).

use crate::http::errors::ApiFailure;
use crate::services::{Caller, ConsoleState, Health};
use crate::wire::{API_VERSION, ErrorCode, HealthStatus, HealthView, MetaResponse};
use axum::Json;
use axum::extract::State;

/// `GET /api/v1/health`, without authentication. `"dev_build": true` only in a development build, the surface
/// of spec 00 §3.4's notice until the console banner and `doctor` exist.
pub(crate) async fn health(State(s): State<ConsoleState>) -> Json<HealthView> {
    let status = match s.svc.lifecycle.health() {
        Health::Starting => HealthStatus::Starting,
        Health::Ok => HealthStatus::Ok,
        Health::Degraded(_) => HealthStatus::Degraded,
        Health::Stopping => HealthStatus::Stopping,
    };
    Json(HealthView {
        status,
        dev_build: s.svc.lifecycle.meta().dev_build,
    })
}

/// `GET /api/v1/meta`.
pub(crate) async fn meta(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
) -> Json<MetaResponse> {
    let m = s.svc.lifecycle.meta();
    Json(MetaResponse {
        daemon_version: m.daemon_version,
        api_version: API_VERSION,
        schema_versions: m.schema_versions,
        boot_id: m.boot_id,
        started_at_ms: m.started_at_ms,
        workspace_id: caller.workspace_id,
        console_url: s.cfg.canonical_origin(),
        dev_build: m.dev_build,
    })
}

/// The fallback of every unmatched path: 404 `not_found` (also `/api/v1/devices/*`, reserved, spec 09 §3.8).
pub(crate) async fn not_found() -> ApiFailure {
    ApiFailure::code(ErrorCode::NotFound)
}
