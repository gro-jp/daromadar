//! Tool catalog, registry and handlers for daromadar, reachable only through the dispatcher.
//!
//! This crate holds what spec 16 places on the tools side of the dispatch pipeline:
//!
//! - the catalog ([`catalog`]): one [`ToolSpec`] per tool with its schema, annotations, class, Cedar action and
//!   group, and the plain-data [`ToolDescriptor`](dispatch::ToolDescriptor) list that `daromadar-mcp` serves
//!   (spec 16 §5);
//! - the argument parser ([`parse`]): schema validation, defaults and normalisation into a [`ParsedCall`]
//!   (spec 16 §7.3);
//! - the resource binding and the call digest ([`binding`], [`digest`]): the canon record that approvals,
//!   once-grants and the pre-execution check compare (spec 16 §7.5);
//! - the permit gate ([`permit`], [`registry`]): handlers run only through [`ToolRegistry::execute`] with a
//!   single-use [`DispatchPermit`] that only the runtime's dispatcher can mint (spec 14 INV-05, spec 16 §7.2);
//! - the service ports the handlers call ([`services`]) and the outcome and result model ([`outcome`],
//!   [`result`]).
//!
//! At milestone M2 the catalog holds `ask_user`, `notify_user` and `artifact_read`, plus `dev_effect_append` in a
//! build with the `dev-tools` feature and `[dev] tools = true` (spec 16 §5.2). Result shaping, scrubbing, the
//! catalog handlers and the registry constructor arrive with the next tools package; until then registries are
//! built by the `test_util` builder (feature `test-util`).
//!
//! The dispatch vocabulary lives in `daromadar-types` and is re-exported here as [`dispatch`], so handler code
//! imports one path.
#![forbid(unsafe_code)]

pub mod binding;
pub mod catalog;
pub mod config;
pub mod ctx;
pub mod digest;
pub mod error;
pub mod outcome;
pub mod parse;
pub mod permit;
pub mod registry;
pub mod result;
pub mod schemas;
pub mod services;
pub mod text;

#[cfg(any(test, feature = "test-util"))]
pub mod test_util;

#[cfg(doctest)]
pub mod redteam;

#[cfg(test)]
mod tests;

pub use daromadar_types::dispatch;

pub use binding::{HttpMethod, Origin, ResourceBinding, VaultHandle, WorkspacePath};
pub use catalog::{ActionRule, Annotations, ClassRule, Latency, ToolCatalog, ToolGroup, ToolSpec};
pub use config::ToolsConfig;
pub use ctx::ToolCtx;
pub use error::{ToolError, ToolErrorKind};
pub use outcome::{
    DenyCode, ErrorCode, FinishCtx, Finished, OutNode, Outcome, PausedBy, RawImage, StatusResult,
    ToolOutput,
};
pub use parse::{ArgProblem, ArgProblems, ParseEnv, ParseFailure, ParsedCall, TypedArgs};
pub use permit::{DispatchPermit, PermitMint};
pub use registry::{ApprovalSummary, ToolRegistry};
pub use result::{StoredResult, UntrustedSource, UntrustedSpan};
pub use services::{ArtifactStore, InteractionService, ToolServices, Trust};
