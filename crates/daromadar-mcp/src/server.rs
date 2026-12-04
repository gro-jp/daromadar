//! The listener's public face (spec 16 §2.4): [`McpEndpoint`], [`McpHandle`], [`McpServerParts`] and
//! [`McpError`]. Binding and the accept task live in the crate's `system` module ([`McpHttpServer::start`],
//! [`McpHandle::shutdown`]).

use crate::auth::AuthCache;
use crate::canary::McpCanaryTokens;
use crate::config::McpConfigError;
use crate::guard::InflightHooks;
use crate::perimeter::MCP_PATH;
use crate::sdk::{McpBackend, McpServer};
use crate::watch::McpAttemptWatch;
use daromadar_types::dispatch::TurnCredentials;
use daromadar_types::{Clock, Entropy};
use std::fmt;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Where the server listens: written into every per-turn client config (spec 16 §4.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpEndpoint {
    /// `http://127.0.0.1:<port>/mcp`.
    pub url: String,
    /// The bound port.
    pub port: u16,
}

impl McpEndpoint {
    /// The endpoint of a listener bound to `127.0.0.1:<port>`.
    pub fn new(port: u16) -> Self {
        Self {
            url: format!("http://127.0.0.1:{port}{MCP_PATH}"),
            port,
        }
    }
}

/// Starts the MCP listener (spec 16 §2.4); see [`McpHttpServer::start`].
#[derive(Debug)]
pub struct McpHttpServer;

/// What [`McpHttpServer::start`] wires together. The daemon builds every part; the server keeps them for its
/// lifetime.
pub struct McpServerParts {
    /// The SDK implementation whose service sits behind the perimeter.
    pub server: Arc<dyn McpServer>,
    /// The tool list and the call path.
    pub backend: Arc<dyn McpBackend>,
    /// The runtime's token lookup.
    pub credentials: Arc<dyn TurnCredentials>,
    /// The positive-lookup cache, built from `mcp.auth_cache_entries` and `mcp.auth_cache_ttl`.
    pub auth: Arc<AuthCache>,
    /// The in-flight call registry.
    pub inflight: Arc<dyn InflightHooks>,
    /// The server clock (cache ages, token and canary expiry).
    pub clock: Arc<dyn Clock>,
    /// Entropy for canary bearers ([`McpToken::generate`](daromadar_types::dispatch::McpToken::generate)).
    pub entropy: Arc<dyn Entropy>,
}

impl fmt::Debug for McpServerParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServerParts").finish_non_exhaustive()
    }
}

/// A running listener. The daemon hands [`Self::watch`] to the runtime as its `Arc<dyn AttemptRevocations>` and
/// [`Self::canary`] to the provider harnesses (behind the wrapper that registers each bearer with the scrubber).
pub struct McpHandle {
    /// Where the server listens.
    pub endpoint: McpEndpoint,
    /// The revocation callbacks for the runtime.
    pub watch: Arc<McpAttemptWatch>,
    /// The canary bearer registry.
    pub canary: Arc<McpCanaryTokens>,
    pub(crate) inflight: Arc<dyn InflightHooks>,
    pub(crate) stop: CancellationToken,
    pub(crate) task: JoinHandle<std::io::Result<()>>,
}

impl fmt::Debug for McpHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpHandle")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

/// The listener could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum McpError {
    /// The `[mcp]` configuration is invalid (exit 78).
    #[error(transparent)]
    Config(#[from] McpConfigError),
    /// Binding `127.0.0.1:<port>` failed; boot aborts.
    #[error("cannot listen on the MCP address: {0}")]
    Bind(#[source] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_url_is_loopback_mcp_path() {
        let endpoint = McpEndpoint::new(51234);
        assert_eq!(endpoint.url, "http://127.0.0.1:51234/mcp");
        assert_eq!(endpoint.port, 51234);
    }

    #[test]
    fn errors_name_the_rule_not_a_value() {
        let config = McpError::from(McpConfigError::NonLoopbackBind);
        assert!(config.to_string().contains("mcp.bind"));
        let bind = McpError::Bind(std::io::Error::from(std::io::ErrorKind::AddrInUse));
        assert!(
            bind.to_string()
                .starts_with("cannot listen on the MCP address")
        );
        assert!(format!("{:?}", McpHttpServer).contains("McpHttpServer"));
    }

    struct NoServer;
    impl McpServer for NoServer {
        fn protocol_versions(&self) -> &'static [&'static str] {
            &["2026-07-28"]
        }
        fn service(&self, _backend: Arc<dyn McpBackend>) -> crate::McpService {
            crate::McpService::new(tower::service_fn(|_req| async {
                Ok::<_, std::convert::Infallible>(axum::http::Response::new(
                    axum::body::Body::empty(),
                ))
            }))
        }
    }

    struct NoBackend(crate::ServerIdentity);
    #[async_trait::async_trait]
    impl McpBackend for NoBackend {
        fn identity(&self) -> &crate::ServerIdentity {
            &self.0
        }
        fn tool_descriptors(&self) -> &[daromadar_types::dispatch::ToolDescriptor] {
            &[]
        }
        async fn call_tool(&self, _call: crate::McpToolCall) -> crate::McpCallOutcome {
            crate::McpCallOutcome::UnknownTool
        }
    }

    #[tokio::test]
    async fn parts_and_handle_debug_print_no_secrets() {
        let s = crate::test_support::Setup::new();
        let parts = McpServerParts {
            server: Arc::new(NoServer),
            backend: Arc::new(NoBackend(crate::ServerIdentity {
                name: "daromadar",
                version: "0.0.0",
                instructions: "",
            })),
            credentials: s.creds.clone(),
            auth: s.cache.clone(),
            inflight: s.hooks.clone(),
            clock: s.clock.clone(),
            entropy: s.entropy.clone(),
        };
        assert_eq!(parts.server.protocol_versions(), ["2026-07-28"]);
        assert!(parts.backend.tool_descriptors().is_empty());
        assert_eq!(parts.backend.identity().name, "daromadar");
        assert!(format!("{parts:?}").starts_with("McpServerParts"));
        let handle = McpHandle {
            endpoint: McpEndpoint::new(4242),
            watch: s.watch.clone(),
            canary: s.canary.clone(),
            inflight: s.hooks.clone(),
            stop: CancellationToken::new(),
            task: tokio::spawn(async { Ok(()) }),
        };
        let printed = format!("{handle:?}");
        assert!(printed.contains("http://127.0.0.1:4242/mcp"), "{printed}");
        assert!(format!("{:?}", s.cache).starts_with("AuthCache"));
    }
}
