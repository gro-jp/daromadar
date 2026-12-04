//! The SDK seam (spec 16 §2.4). Everything here is SDK-independent: no rmcp type appears in a public signature
//! outside the module that implements [`McpServer`] with rmcp.
//!
//! The perimeter (spec 16 §2.3) puts an [`AuthContext`] and a [`RequestMeta`] into the extensions of every
//! request it forwards to [`McpServer::service`]; the server implementation reads them from there.

use crate::auth::AuthContext;
use axum::body::Body;
use axum::http::{Request, Response};
use daromadar_types::dispatch::{CancelSignal, McpEra, ProgressHook, ToolDescriptor, ToolResult};
use std::convert::Infallible;
use std::sync::Arc;

/// The protocol era of one request (spec 16 §3.1). Until M2b only `Modern` is served; the perimeter answers a
/// `Legacy` request with 400 and JSON-RPC −32600 (spec 16 §3.2, decision 69).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Era {
    /// `initialize`-based revisions (2025-06-18, 2025-11-25), and requests that name no revision at all.
    Legacy,
    /// The stateless revision 2026-07-28.
    Modern,
}

impl Era {
    /// The same era in the dispatch vocabulary (`CallOrigin::Mcp.era`).
    pub fn to_dispatch(self) -> McpEra {
        match self {
            Era::Legacy => McpEra::Legacy,
            Era::Modern => McpEra::Modern,
        }
    }
}

/// What the perimeter parsed from a request it forwards (perimeter step 11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestMeta {
    /// The era (spec 16 §3.1).
    pub era: Era,
    /// The `MCP-Protocol-Version` header, if present.
    pub protocol_version: Option<String>,
    /// The JSON-RPC `method`.
    pub method: String,
    /// The JSON-RPC `id`, kept verbatim.
    pub id: JsonRpcId,
}

/// A JSON-RPC request id: a string or an integer, kept verbatim (spec 16 §2.4).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum JsonRpcId {
    /// An integer id (one that fits `i64`).
    Num(i64),
    /// A string id.
    Str(String),
}

impl JsonRpcId {
    /// The id of a JSON value: a string, or an integer that fits `i64`. `None` for anything else (`null`, a
    /// fraction, a number outside `i64`, an object, an array, a boolean).
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        match value {
            serde_json::Value::String(s) => Some(JsonRpcId::Str(s.clone())),
            serde_json::Value::Number(n) => n.as_i64().map(JsonRpcId::Num),
            _ => None,
        }
    }

    /// The id as a JSON value.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            JsonRpcId::Num(n) => serde_json::Value::from(*n),
            JsonRpcId::Str(s) => serde_json::Value::from(s.as_str()),
        }
    }
}

/// The server's name, version and instructions (spec 16 §3.2, §3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerIdentity {
    /// `"daromadar"`.
    pub name: &'static str,
    /// The package version.
    pub version: &'static str,
    /// `daromadar_tools::text::SERVER_INSTRUCTIONS`, handed over by the daemon.
    pub instructions: &'static str,
}

/// Our side of the seam: the tool list and the call path (spec 16 §2.4). Implemented once in production
/// (`DaromadarBackend`) and by fakes in tests.
#[async_trait::async_trait]
pub trait McpBackend: Send + Sync + 'static {
    /// The server identity.
    fn identity(&self) -> &ServerIdentity;
    /// The tool list, handed over by the daemon from `ToolRegistry::descriptors()`, in catalog order, identical
    /// for every caller.
    fn tool_descriptors(&self) -> &[ToolDescriptor];
    /// Runs one `tools/call`.
    async fn call_tool(&self, call: McpToolCall) -> McpCallOutcome;
}

/// One `tools/call` as the backend sees it.
#[derive(Debug)]
pub struct McpToolCall {
    /// The authenticated caller, from the perimeter.
    pub auth: AuthContext,
    /// The request's era, protocol version, method and id.
    pub meta: RequestMeta,
    /// `params.name`.
    pub name: String,
    /// `params.arguments` (an empty map when absent).
    pub arguments: serde_json::Map<String, serde_json::Value>,
    /// `params._meta.progressToken`, verbatim.
    pub progress_token: Option<serde_json::Value>,
    /// `params._meta`, verbatim (an empty map when absent).
    pub request_meta: serde_json::Map<String, serde_json::Value>,
    /// Progress reporting; a no-op without a progress token.
    pub progress: Arc<dyn ProgressHook>,
    /// The call's cancellation.
    pub cancel: CancelSignal,
}

/// The backend's answer to a `tools/call`.
#[derive(Debug)]
pub enum McpCallOutcome {
    /// A tool result, encoded per era and principal (spec 16 §6.1).
    Result(ToolResult),
    /// JSON-RPC −32602 `unknown tool: <name>`.
    UnknownTool,
    /// JSON-RPC −32602 `missing or malformed call id` (spec 16 §7.4 step 5).
    InvalidCallId,
}

/// The service an [`McpServer`] mounts behind the perimeter.
pub type McpService = tower::util::BoxCloneService<Request<Body>, Response<Body>, Infallible>;

/// The SDK seam: one production implementation over rmcp. Swapping the SDK means another implementation of this
/// trait; the perimeter, backend, tokens and tools stay unchanged.
pub trait McpServer: Send + Sync + 'static {
    /// The protocol revisions served, newest first.
    fn protocol_versions(&self) -> &'static [&'static str];
    /// The service mounted behind the perimeter at `/mcp`.
    fn service(&self, backend: Arc<dyn McpBackend>) -> McpService;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_rpc_id_kept_verbatim() {
        assert_eq!(JsonRpcId::from_json(&json!(7)), Some(JsonRpcId::Num(7)));
        assert_eq!(JsonRpcId::from_json(&json!(-1)), Some(JsonRpcId::Num(-1)));
        assert_eq!(
            JsonRpcId::from_json(&json!("server-discover-probe-1")),
            Some(JsonRpcId::Str("server-discover-probe-1".into()))
        );
        for bad in [
            json!(null),
            json!(1.5),
            json!(u64::MAX),
            json!(true),
            json!([1]),
            json!({}),
        ] {
            assert_eq!(JsonRpcId::from_json(&bad), None, "{bad}");
        }
        assert_eq!(JsonRpcId::Num(0).to_json(), json!(0));
        assert_eq!(JsonRpcId::Str("1".into()).to_json(), json!("1"));
    }

    #[test]
    fn era_maps_to_dispatch_vocabulary() {
        assert_eq!(Era::Legacy.to_dispatch(), McpEra::Legacy);
        assert_eq!(Era::Modern.to_dispatch(), McpEra::Modern);
    }
}
