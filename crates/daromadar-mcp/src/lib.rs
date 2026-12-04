//! Loopback MCP server for daromadar with per-turn bearer authentication (spec 16).
//!
//! The vendor CLIs reach daromadar's tools here, at `http://127.0.0.1:<port>/mcp`. Every request first passes
//! the [`perimeter`] (spec 16 §2.3): path, method, `Host`, `Origin`, the per-turn bearer, content type, size and
//! JSON shape, in that order, before any MCP SDK code sees it. This crate depends on `daromadar-types` only
//! (spec 00 rule R12): the runtime's token lookup ([`TurnCredentials`](daromadar_types::dispatch::TurnCredentials))
//! and dispatcher arrive as trait objects from the daemon, and the tool list arrives as data.
//!
//! | module | contents | spec |
//! |---|---|---|
//! | [`config`] | [`McpConfig`], the `[mcp]` table, and its boot checks | 16 §10 |
//! | [`perimeter`] | the perimeter checks 1 to 11, the era refusal until M2b, [`router`] | 16 §2.3, §3.1, §3.2 |
//! | [`auth`] | [`AuthCache`], [`AuthContext`], [`Principal`], the constant-time compare | 16 §4.2 |
//! | [`canary`] | [`McpCanaryTokens`], in-memory bearers for the canary self-test | 16 §4.2a |
//! | [`watch`] | [`McpAttemptWatch`], the runtime's revocation callbacks | 16 §4.3 |
//! | [`guard`] | the response guard, [`InflightHooks`], [`RequestInstance`] | 16 §8.1 |
//! | [`sdk`] | the SDK seam: [`McpServer`], [`McpBackend`], [`RequestMeta`], [`Era`] | 16 §2.4 |
//! | `server`, `system` | [`McpHttpServer::start`], [`McpHandle`], [`McpEndpoint`] | 16 §2.1, §2.4 |
//!
//! Until M2b (`m2b-mcp`) only the modern era (2026-07-28) is served: a request of the legacy era gets HTTP 400
//! with JSON-RPC −32600 and is never forwarded (spec 16 §3.2, decision 69).
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod auth;
pub mod canary;
pub mod config;
pub mod guard;
pub mod perimeter;
pub mod sdk;
mod server;
mod system;
pub mod watch;

#[cfg(test)]
mod redteam;
#[cfg(test)]
mod test_support;

pub use auth::{AuthCache, AuthContext, AuthError, Principal, TokenKey};
pub use canary::McpCanaryTokens;
pub use config::{McpConfig, McpConfigError};
pub use guard::{InflightHooks, RequestInstance};
pub use perimeter::{PerimeterConfig, PerimeterParts, router};
pub use sdk::{
    Era, JsonRpcId, McpBackend, McpCallOutcome, McpServer, McpService, McpToolCall, RequestMeta,
    ServerIdentity,
};
pub use server::{McpEndpoint, McpError, McpHandle, McpHttpServer, McpServerParts};
pub use watch::McpAttemptWatch;
