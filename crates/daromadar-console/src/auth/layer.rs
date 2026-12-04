//! The `/api/v1` bearer layer (spec 09 §3.7, §3.5, §4.1; spec 14 INV-22).
//!
//! Order, as spec 09 §4.1 lists it: bearer token, then the JSON content type on bodies. A request passes only
//! when all of this holds, and otherwise gets 401 `unauthenticated` without detail:
//! - `Authorization: Bearer <token>` is present (a `Cookie` alone is not enough) and the token is well formed;
//! - `AuthStore::token_by_hash` returns a row for its SHA-256 (the daemon's adapter returns one only when the hash
//!   equals the in-memory hash of `<data>/local-api.token` and the row's `auth_mac` verifies);
//! - the row's hash equals the presented hash (compared without an early exit), its kind is `local_cli`, it
//!   carries the `owner` scope, and it is neither revoked nor expired.
//!
//! The [`Caller`]'s workspace and actor come from that row's MAC'd fields only. `last_used_at_ms` is written at most
//! once per 60 s; a failed write is logged and does not fail the request.

use super::token;
use crate::http::errors::ApiFailure;
use crate::http::extract::{has_body, is_json};
use crate::http::trace::trace_of;
use crate::services::{ApiTokenKind, ApiTokenRow, Caller, CallerVia, ConsoleState, ServiceError};
use crate::wire::ErrorCode;
use axum::extract::{Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use daromadar_types::TraceContext;

/// How long after a recorded use the next use is written again (spec 09 §3.7).
pub(crate) const TOUCH_INTERVAL_MS: i64 = 60_000;

/// The scope every v1 `local_cli` token carries (spec 09 §3.7).
pub(crate) const OWNER_SCOPE: &str = "owner";

/// The token text of an `Authorization: Bearer <token>` header (scheme case-insensitive).
fn bearer(req: &Request) -> Option<&str> {
    let value = req.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token)
}

/// `true` when the row may authenticate at `now_ms`.
pub(crate) fn row_admits(row: &ApiTokenRow, presented: &[u8; 32], now_ms: i64) -> bool {
    token::hashes_equal(&row.token_hash, presented)
        && row.kind == ApiTokenKind::LocalCli
        && row.scopes.iter().any(|s| s == OWNER_SCOPE)
        && row.revoked_at_ms.is_none()
        && row.expires_at_ms.is_none_or(|exp| now_ms < exp)
}

/// Middleware on every authenticated `/api/v1` route.
pub(crate) async fn require_bearer(
    State(state): State<ConsoleState>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(presented) = bearer(&req).and_then(token::hash_presented) else {
        return ApiFailure::unauthenticated().into_response();
    };
    let row = match state.auth.token_by_hash(presented).await {
        Ok(Some(row)) => row,
        Ok(None) => return ApiFailure::unauthenticated().into_response(),
        // A store that is down or failed is 503 or 500; any other error fails closed as 401.
        Err(e @ (ServiceError::Unavailable(_) | ServiceError::Internal { .. })) => {
            return ApiFailure::from(e).into_response();
        }
        Err(_) => return ApiFailure::unauthenticated().into_response(),
    };
    let now_ms = state.clock.now_ms();
    if !row_admits(&row, &presented, now_ms) {
        return ApiFailure::unauthenticated().into_response();
    }
    if row
        .last_used_at_ms
        .is_none_or(|last| now_ms.saturating_sub(last) >= TOUCH_INTERVAL_MS)
        && let Err(e) = state.auth.touch_token(row.token_id, now_ms).await
    {
        tracing::warn!(target: "daromadar_console::auth", token_id = %row.token_id, error = %e, "touch_token failed");
    }
    if has_body(req.headers()) && !is_json(req.headers()) {
        return ApiFailure::code(ErrorCode::UnsupportedMediaType).into_response();
    }
    let trace = req
        .extensions()
        .get::<TraceContext>()
        .copied()
        .unwrap_or_else(|| trace_of(state.ids.new_id()));
    req.extensions_mut().insert(Caller {
        workspace_id: row.workspace_id,
        actor_id: row.actor_id,
        via: CallerVia::ApiToken {
            token_id: row.token_id,
        },
        reauth_fresh: false,
        trace,
    });
    next.run(req).await
}
