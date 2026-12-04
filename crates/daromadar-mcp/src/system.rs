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
    /// Stops the listener: canary bearers end and no new connection is accepted; open connections get
    /// `grace_ms` (`mcp.shutdown_grace`) to finish. After that every in-flight call is cancelled with `Shutdown`
    /// (spec 16 §8.1) and the accept task is stopped.
    pub async fn shutdown(mut self, grace_ms: u64) {
        self.canary.stop_serving();
        self.stop.cancel();
        let grace = Duration::from_millis(grace_ms);
        if tokio::time::timeout(grace, &mut self.task).await.is_err() {
            self.inflight.shutdown();
            self.task.abort();
            // The task ends at once after abort; its JoinError (cancelled) carries nothing to report.
            let _ = (&mut self.task).await;
        }
    }
}
