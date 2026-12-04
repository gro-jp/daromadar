//! Web console and local HTTP API for daromadar (Axum, Maud, HTMX, SSE).
//!
//! This crate serves `/api/v1`, the versioned JSON API on `127.0.0.1:3939` that the `daromadar` CLI uses
//! (spec 09). It never touches the database: every datum comes through the service traits of [`services`], which
//! `daromadar-daemon` implements, so the crate depends on `daromadar-types` only (spec 00 §2 row 30) and all of its
//! tests run in the fast tier on the fakes of `test_util` (feature `test-util`).
//!
//! What it holds at milestone M2 (spec 11 §3.4):
//!
//! - [`router`]: the Host guard (421, and 308 for `localhost` / `[::1]`), the security headers, the body cap,
//!   request tracing, the bearer layer and the M2 routes: `GET /api/v1/health`, `GET /api/v1/meta`,
//!   `POST`/`GET /api/v1/runs`, `GET /api/v1/runs/{id}`, `…/transcript`, `…/tool-calls`, `…/usage`,
//!   `POST …/cancel`, `…/resume`, `…/answer`, `GET /api/v1/approvals`, `GET /api/v1/approvals/{id}` and
//!   `POST /api/v1/approvals/{id}/decision`;
//! - [`serve`]: serves the router on a loopback listener until shutdown;
//! - [`config`]: the `[console]` and `[api]` tables, with the loopback rule;
//! - [`auth::token`]: the local API token format and its hash;
//! - [`wire`]: the request and response shapes, shared with the CLI.
//!
//! The web pages, sessions, CSRF, re-authentication and the SSE streams arrive with `m7-console`.
#![forbid(unsafe_code)]

mod api;
pub mod auth;
pub mod config;
mod http;
pub mod services;
mod system;
pub mod wire;

#[cfg(any(test, feature = "test-util"))]
pub mod test_util;

#[cfg(test)]
mod tests;

pub use api::router;
pub use config::{ApiConfig, ConfigError, ConsoleConfig};
pub use services::{
    ApprovalService, AuthStore, Caller, CallerVia, ConsoleState, LifecycleService, RunService,
    ServiceError, Services,
};
pub use system::{ConsoleError, serve};
