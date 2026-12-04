//! The only code of this crate that touches the operating system (spec 00 §5, spec 16 §2.4): binding the
//! loopback listener, running the accept task and stopping it. Like every `system` module it is left out of the
//! fast coverage gate and measured in the merged report.

use crate::canary::McpCanaryTokens;
use crate::config::McpConfig;
use crate::perimeter::{PerimeterConfig, PerimeterParts, router};
use crate::server::{McpEndpoint, McpError, McpHandle, McpHttpServer, McpServerParts};
use crate::watch::McpAttemptWatch;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

impl McpHttpServer {
    /// Binds `mcp.bind` (IPv4 loopback only; port 0 = ephemeral), mounts the perimeter in front of
    /// `parts.server`'s service for `parts.backend`, and spawns the accept task. A bind failure aborts boot. The
    /// daemon calls this only after the startup reconciler ended every attempt the previous process left open
    /// (spec 16 §4.3, crash matrix C17). Canary bearers can be opened from the moment this returns.
    pub async fn start(cfg: &McpConfig, parts: McpServerParts) -> Result<McpHandle, McpError> {
        let addr = cfg.bind_addr()?;
        // SYSTEM: the crate's one socket, bound to 127.0.0.1 only (spec 14 INV-15).
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(McpError::Bind)?;
        let port = listener.local_addr().map_err(McpError::Bind)?.port();
        let endpoint = McpEndpoint::new(port);

        let expected_tools = parts
            .backend
            .tool_descriptors()
            .iter()
            .map(|d| d.name.clone())
            .collect();
        let canary = Arc::new(McpCanaryTokens::new(
            parts.clock.clone(),
            parts.entropy.clone(),
            expected_tools,
            cfg.client_timeout.as_ms(),
        ));
        let watch = Arc::new(McpAttemptWatch::new(
            parts.auth.clone(),
            parts.inflight.clone(),
        ));
        let app = router(
            PerimeterConfig::new(cfg, port),
            PerimeterParts {
                auth: parts.auth,
                credentials: parts.credentials,
                canary: canary.clone(),
                inflight: parts.inflight.clone(),
            },
            parts.server.service(parts.backend),
        );

        let stop = CancellationToken::new();
        let signal = stop.clone().cancelled_owned();
        // SYSTEM: the accept loop runs as its own task until shutdown.
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(signal)
                .await
        });
        canary.set_serving(endpoint.url.clone());
        Ok(McpHandle {
            endpoint,
            watch,
            canary,
            inflight: parts.inflight,
            stop,
            task,
        })
    }
}

impl McpHandle {
    /// Stops the listener: canary bearers end and no new connection is accepted; open connections and in-flight
    /// calls get `grace_ms` (`mcp.shutdown_grace`) to finish. When the grace has passed, every call still in
    /// flight is cancelled with `Shutdown` (spec 16 §8.1), whether its connection is still open or not: a call
    /// runs in a task of its own and can outlive its connection (a Legacy disconnect is no cancel). Then an
    /// accept task that is still serving a connection is stopped. It returns before the grace ends only when every
    /// connection closed and no call is in flight.
    pub async fn shutdown(mut self, grace_ms: u64) {
        self.canary.stop_serving();
        self.stop.cancel();
        // SYSTEM: the grace runs on the runtime's timer.
        let grace = tokio::time::sleep(Duration::from_millis(grace_ms));
        let drained = tokio::time::timeout_at(grace.deadline(), &mut self.task)
            .await
            .is_ok();
        if drained && self.inflight.is_idle() {
            return;
        }
        grace.await;
        self.inflight.shutdown();
        if !drained {
            self.task.abort();
            // The task ends at once after abort; its JoinError (cancelled) carries nothing to report.
            let _ = (&mut self.task).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::McpEndpoint;
    use crate::test_support::{Hook, PORT, Setup};
    use daromadar_types::ProviderId;
    use daromadar_types::dispatch::CanaryTokens as _;
    use tokio::task::JoinHandle;

    fn handle(s: &Setup, task: JoinHandle<std::io::Result<()>>) -> McpHandle {
        s.canary.set_serving(format!("http://127.0.0.1:{PORT}/mcp"));
        McpHandle {
            endpoint: McpEndpoint::new(PORT),
            watch: s.watch.clone(),
            canary: s.canary.clone(),
            inflight: s.hooks.clone(),
            stop: CancellationToken::new(),
            task,
        }
    }

    /// An accept task that has ended, as axum's does once every connection closed.
    async fn drained_task() -> JoinHandle<std::io::Result<()>> {
        let task = tokio::spawn(async { Ok(()) });
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        task
    }

    fn shutdowns(s: &Setup) -> usize {
        s.hooks
            .calls()
            .iter()
            .filter(|c| **c == Hook::Shutdown)
            .count()
    }

    #[tokio::test]
    async fn shutdown_returns_at_once_when_drained_and_idle() {
        let s = Setup::new();
        let h = handle(&s, drained_task().await);
        let stop = h.stop.clone();
        tokio::time::timeout(Duration::from_secs(5), h.shutdown(600_000))
            .await
            .expect("nothing left to wait for");
        assert!(stop.is_cancelled());
        assert!(
            s.canary
                .open(&ProviderId::claude(), s.now() + 60_000)
                .is_err()
        );
        assert_eq!(shutdowns(&s), 0);
    }

    #[tokio::test]
    async fn shutdown_cancels_a_call_that_outlived_its_connection() {
        let s = Setup::new();
        let h = handle(&s, drained_task().await);
        s.hooks.set_busy(true);
        h.shutdown(0).await;
        assert_eq!(shutdowns(&s), 1);
    }

    #[tokio::test]
    async fn shutdown_cancels_calls_and_stops_a_task_still_serving() {
        let s = Setup::new();
        let task = tokio::spawn(std::future::pending::<std::io::Result<()>>());
        let accept = task.abort_handle();
        handle(&s, task).shutdown(0).await;
        assert_eq!(shutdowns(&s), 1);
        assert!(accept.is_finished());
    }
}
