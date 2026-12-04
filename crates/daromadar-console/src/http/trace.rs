//! Request ids and request tracing (spec 09 §2.2, §4.1).
//!
//! Each request gets an id from the injected `IdGen`, which also seeds the [`TraceContext`] the auth layer puts in
//! the [`crate::Caller`]. The trace event records method, matched route template, status and latency (from the
//! injected `Clock`); never a body, a query string or a header value. OTel spans arrive with `m4-telemetry`.

use crate::services::ConsoleState;
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use daromadar_types::TraceContext;
use daromadar_types::trace::{SpanId, TraceId};

const FALLBACK_TRACE_ID: TraceId = match TraceId::from_bytes([1; 16]) {
    Some(id) => id,
    None => panic!("a non-zero trace id"),
};
const FALLBACK_SPAN_ID: SpanId = match SpanId::from_bytes([1; 8]) {
    Some(id) => id,
    None => panic!("a non-zero span id"),
};

/// The trace context of one request id: the id's 16 bytes as the trace id and its last 8 as the span id (never
/// all zero for a UUIDv7; a fixed non-zero id stands in otherwise).
pub(crate) fn trace_of(request_id: uuid::Uuid) -> TraceContext {
    let bytes = *request_id.as_bytes();
    let mut span = [0u8; 8];
    span.copy_from_slice(&bytes[8..]);
    TraceContext::new(
        TraceId::from_bytes(bytes).unwrap_or(FALLBACK_TRACE_ID),
        SpanId::from_bytes(span).unwrap_or(FALLBACK_SPAN_ID),
        false,
    )
}

/// Middleware: assigns the request id, inserts its [`TraceContext`] as a request extension and traces the request.
pub(crate) async fn request_trace(
    State(state): State<ConsoleState>,
    mut req: Request,
    next: Next,
) -> Response {
    let request_id = state.ids.new_id();
    let started_ms = state.clock.now_ms();
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "<unmatched>".to_owned(), |p| p.as_str().to_owned());
    req.extensions_mut().insert(trace_of(request_id));
    let response = next.run(req).await;
    let latency_ms = state.clock.now_ms().saturating_sub(started_ms);
    tracing::info!(
        target: "daromadar_console::http",
        %request_id,
        method = %method,
        route = %route,
        status = response.status().as_u16(),
        latency_ms,
        "request"
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_ids_from_request_ids() {
        let id = uuid::Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);
        let t = trace_of(id);
        assert_eq!(t.trace_id.to_string(), "01900000000070008000000000000001");
        assert_eq!(t.span_id.to_string(), "8000000000000001");
        let nil = trace_of(uuid::Uuid::nil());
        assert_eq!(nil.trace_id, FALLBACK_TRACE_ID);
        assert_eq!(nil.span_id, FALLBACK_SPAN_ID);
    }
}
