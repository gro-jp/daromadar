//! The response guard (spec 16 §8.1) and the hooks through which the perimeter and
//! [`McpAttemptWatch`](crate::McpAttemptWatch) reach the in-flight call registry.
//!
//! Every request the perimeter forwards gets a [`RequestInstance`], an id the server assigns per HTTP request
//! (spec 16 §7.4 step 2). The perimeter wraps the pending service future, and the body of a
//! `text/event-stream` response, in a guard: a drop of either before its end calls
//! [`InflightHooks::on_disconnect`]. The future matters for a call that answers in JSON, which has no body until
//! its end. The guard does not rely on the SDK's own cancellation, which the server never passes on.

use crate::auth::TokenKey;
use crate::sdk::{Era, JsonRpcId};
use axum::body::{Body, BodyDataStream, Bytes};
use daromadar_types::{RunId, TurnId};
use futures::Stream;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

/// The server's id of one HTTP request that passed the perimeter, put into the request's extensions.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestInstance(pub(crate) u64);

impl RequestInstance {
    /// The number behind the id (unique per server process).
    pub fn get(self) -> u64 {
        self.0
    }
}

/// What the perimeter and [`McpAttemptWatch`](crate::McpAttemptWatch) tell the in-flight call registry
/// (spec 16 §8.1). Implemented by the registry; every method is idempotent and non-blocking.
pub trait InflightHooks: Send + Sync + 'static {
    /// `notifications/cancelled {requestId}` under the bearer `token_key`: cancel every live entry indexed
    /// `(token_key, request_id)` with `ClientCancelled` (ids can repeat across connections, spec 16 §7.4 step 2).
    fn cancel_request(&self, token_key: TokenKey, request_id: &JsonRpcId);
    /// The response of `instance` was dropped before its end: a no-op for `Legacy`, a cancel with
    /// `ClientDisconnected` for `Modern`.
    fn on_disconnect(&self, instance: RequestInstance, era: Era);
    /// The attempt's gate closed, or the attempt ended: cancel its in-flight calls with `TokenRevoked`.
    fn revoke_turn(&self, turn_id: TurnId);
    /// The run was cancelled: cancel the in-flight calls of every attempt of the run with `TokenRevoked`.
    fn revoke_run(&self, run_id: RunId);
    /// `mcp.shutdown_grace` has passed during shutdown: cancel every in-flight call with `Shutdown`.
    fn shutdown(&self);
    /// No call is in flight: every entry has left the registry. Asked once at shutdown, after every connection
    /// closed, so that the rest of `mcp.shutdown_grace` is not waited out for nothing.
    fn is_idle(&self) -> bool;
}

/// Fires [`InflightHooks::on_disconnect`] when dropped while armed.
pub(crate) struct DisconnectGuard {
    hooks: Arc<dyn InflightHooks>,
    instance: RequestInstance,
    era: Era,
    armed: bool,
}

impl DisconnectGuard {
    pub(crate) fn new(hooks: Arc<dyn InflightHooks>, instance: RequestInstance, era: Era) -> Self {
        Self {
            hooks,
            instance,
            era,
            armed: true,
        }
    }

    /// The response reached its end: dropping the guard now reports nothing.
    pub(crate) fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        if self.armed {
            self.hooks.on_disconnect(self.instance, self.era);
        }
    }
}

/// `body` with `guard` attached: the guard is disarmed when the body reaches its end, and fires when the body is
/// dropped before that.
pub(crate) fn guard_body(body: Body, guard: DisconnectGuard) -> Body {
    Body::from_stream(GuardedStream {
        inner: body.into_data_stream(),
        guard: Some(guard),
    })
}

struct GuardedStream {
    inner: BodyDataStream,
    guard: Option<DisconnectGuard>,
}

impl Stream for GuardedStream {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = Pin::new(&mut self.inner).poll_next(cx);
        if let Poll::Ready(None) = polled
            && let Some(guard) = self.guard.take()
        {
            guard.disarm();
        }
        polled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Hook, RecordingHooks};
    use futures::StreamExt as _;

    fn guard(hooks: &Arc<RecordingHooks>, era: Era) -> DisconnectGuard {
        DisconnectGuard::new(hooks.clone(), RequestInstance(7), era)
    }

    #[test]
    fn dropped_guard_reports_disconnect_and_disarmed_guard_does_not() {
        let hooks = Arc::new(RecordingHooks::default());
        drop(guard(&hooks, Era::Modern));
        guard(&hooks, Era::Legacy).disarm();
        assert_eq!(
            hooks.calls(),
            vec![Hook::Disconnect(RequestInstance(7), Era::Modern)]
        );
        assert_eq!(RequestInstance(7).get(), 7);
    }

    #[tokio::test]
    async fn guarded_body_read_to_its_end_reports_nothing() {
        let hooks = Arc::new(RecordingHooks::default());
        let body = guard_body(Body::from("data: x\n\n"), guard(&hooks, Era::Modern));
        let mut stream = body.into_data_stream();
        let mut read = Vec::new();
        while let Some(chunk) = stream.next().await {
            read.extend_from_slice(&chunk.unwrap());
        }
        drop(stream);
        assert_eq!(read, b"data: x\n\n");
        assert!(hooks.calls().is_empty());
    }

    #[tokio::test]
    async fn guarded_body_dropped_early_reports_disconnect() {
        let hooks = Arc::new(RecordingHooks::default());
        let chunks: Vec<Result<Bytes, std::io::Error>> =
            vec![Ok(Bytes::from_static(b"a")), Ok(Bytes::from_static(b"b"))];
        let body = guard_body(
            Body::from_stream(futures::stream::iter(chunks)),
            guard(&hooks, Era::Modern),
        );
        let mut stream = body.into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), "a");
        drop(stream);
        assert_eq!(
            hooks.calls(),
            vec![Hook::Disconnect(RequestInstance(7), Era::Modern)]
        );
    }
}
