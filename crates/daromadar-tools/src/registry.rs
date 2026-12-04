//! [`ToolRegistry`]: the catalog plus one crate-private handler per tool, executed only through a permit
//! (spec 16 §7.2, spec 14 INV-05).
//!
//! Handler types and the `ToolHandler` trait are crate-private: nothing outside this crate can obtain a handler
//! or a [`DispatchPermit`] except through the [`PermitMint`] that the registry constructor returns, once, to the
//! composition root (spec 00 R12; SEC-DSP-01 and SEC-DSP-03).
//!
//! By package (M2): the constructor with the catalog handlers (spec 16 §7.2 `new(services, cfg)`) arrives with
//! the result-shaping package, together with `finish`, `render` and `render_stored`; `volume_mark` arrives with
//! `m5-sandbox`. Until then a registry is built by the `test_util` builder (feature `test-util`).

use crate::binding::ResourceBinding;
use crate::catalog::{self, ToolSpec};
use crate::ctx::ToolCtx;
use crate::digest;
use crate::error::{ToolError, ToolErrorKind};
use crate::outcome::ToolOutput;
use crate::parse::{ArgProblems, ParseEnv, ParseFailure, ParsedCall};
use crate::permit::{DispatchPermit, PermitMint};
use daromadar_types::dispatch::ToolDescriptor;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// Approval card text of a call (spec 16 §7.3, spec 09): handles, never secret values.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ApprovalSummary {
    /// The card title.
    pub title: String,
    /// Label and value pairs.
    pub details: Vec<(String, String)>,
}

/// One tool's behaviour (spec 16 §7.3). Crate-private: reached only through [`ToolRegistry`].
#[async_trait::async_trait]
pub(crate) trait ToolHandler: Send + Sync + 'static {
    /// The catalog entry.
    fn spec(&self) -> &'static ToolSpec;

    /// Pure. Schema and semantic validation, defaults, normalisation. No I/O.
    fn parse(&self, args: &Map<String, Value>, env: &ParseEnv) -> Result<ParsedCall, ParseFailure>;

    /// Resolves the live facts that policy and the call digest need. May do read-only I/O. Re-run before an
    /// approved intent executes: a different binding gives a different digest.
    async fn bind(&self, call: &ParsedCall, ctx: &ToolCtx) -> Result<ResourceBinding, ToolError>;

    /// Approval card text. Handles, never secret values.
    fn summary(&self, call: &ParsedCall, binding: &ResourceBinding) -> ApprovalSummary;

    /// Runs the call. Reached only through [`ToolRegistry::execute`] with a matching permit. Must not depend on
    /// the MCP request: it also runs approved intents after the turn ended.
    async fn execute(
        &self,
        call: &ParsedCall,
        binding: &ResourceBinding,
        ctx: &ToolCtx,
    ) -> Result<ToolOutput, ToolError>;
}

/// The catalog and its handlers.
pub struct ToolRegistry {
    handlers: Vec<Arc<dyn ToolHandler>>,
    by_name: BTreeMap<&'static str, usize>,
    descriptors: Vec<ToolDescriptor>,
    catalog_digest: [u8; 32],
}

impl fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.expected_tools())
            .field("catalog_digest", &digest::to_hex(&self.catalog_digest))
            .finish()
    }
}

impl ToolRegistry {
    /// Builds a registry over `handlers` (listing order = slice order) and returns it with its one
    /// [`PermitMint`]. Crate-private: the public constructor with the catalog handlers and the `test_util` builder
    /// call it. A second handler with an already used name is dropped, so names stay unique.
    #[cfg_attr(not(any(test, feature = "test-util")), allow(dead_code))]
    pub(crate) fn from_handlers(handlers: Vec<Arc<dyn ToolHandler>>) -> (ToolRegistry, PermitMint) {
        let mut kept: Vec<Arc<dyn ToolHandler>> = Vec::with_capacity(handlers.len());
        let mut by_name = BTreeMap::new();
        for handler in handlers {
            let name = handler.spec().name;
            if !by_name.contains_key(name) {
                by_name.insert(name, kept.len());
                kept.push(handler);
            }
        }
        let descriptors: Vec<ToolDescriptor> =
            kept.iter().map(|h| catalog::descriptor(h.spec())).collect();
        let catalog_digest = catalog::catalog_digest(&descriptors);
        let registry = ToolRegistry {
            handlers: kept,
            by_name,
            descriptors,
            catalog_digest,
        };
        (registry, PermitMint::new())
    }

    fn handler(&self, name: &str) -> Option<&Arc<dyn ToolHandler>> {
        self.by_name.get(name).and_then(|&i| self.handlers.get(i))
    }

    /// The descriptors in catalog order (spec 16 §5.1).
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.descriptors.clone()
    }

    /// The descriptor names in catalog order: spec 05's `expected_tools`.
    pub fn expected_tools(&self) -> Vec<String> {
        catalog::expected_tools(&self.descriptors)
    }

    /// SHA-256 of `daromadar.tool.catalog.v1` over the descriptors, computed once.
    pub fn catalog_digest(&self) -> [u8; 32] {
        self.catalog_digest
    }

    /// The catalog entry of a listed tool.
    pub fn spec(&self, tool: &str) -> Option<&'static ToolSpec> {
        self.handler(tool).map(|h| h.spec())
    }

    /// Parses a call's arguments (brief §6.1 step 2).
    ///
    /// # Errors
    ///
    /// [`ParseFailure::UnknownTool`] for a tool this registry does not list; [`ParseFailure::Invalid`] with the
    /// problems otherwise.
    pub fn parse(
        &self,
        tool: &str,
        args: &Map<String, Value>,
        env: &ParseEnv,
    ) -> Result<ParsedCall, ParseFailure> {
        self.handler(tool)
            .ok_or(ParseFailure::UnknownTool)?
            .parse(args, env)
    }

    /// Parses a stored intent again from its normalised arguments (`tool_calls.normalized_args`).
    ///
    /// # Errors
    ///
    /// As [`Self::parse`]; a stored value that is not an object is [`ParseFailure::Invalid`].
    pub fn reparse(
        &self,
        tool: &str,
        normalized: &Value,
        env: &ParseEnv,
    ) -> Result<ParsedCall, ParseFailure> {
        let args = normalized
            .as_object()
            .ok_or_else(|| ParseFailure::Invalid(ArgProblems::one("", "must be an object")))?;
        self.parse(tool, args, env)
    }

    /// Resolves the binding of a parsed call (brief §6.1 step 2).
    ///
    /// # Errors
    ///
    /// The handler's error (no ledger row is written for it); `NotFound` for a call of a tool this registry does
    /// not list.
    pub async fn bind(
        &self,
        call: &ParsedCall,
        ctx: &ToolCtx,
    ) -> Result<ResourceBinding, ToolError> {
        self.handler_for(call)?.bind(call, ctx).await
    }

    /// The call digest (spec 16 §7.5).
    pub fn call_digest(call: &ParsedCall, binding: &ResourceBinding) -> [u8; 32] {
        digest::call_digest(call, binding)
    }

    /// The approval card text of a call; the tool title alone for a tool this registry does not list.
    pub fn summary(&self, call: &ParsedCall, binding: &ResourceBinding) -> ApprovalSummary {
        match self.handler_for(call) {
            Ok(h) => h.summary(call, binding),
            Err(_) => ApprovalSummary {
                title: call.tool.title.to_owned(),
                details: Vec::new(),
            },
        }
    }

    /// Runs the call. Consumes the permit and rejects with [`ToolErrorKind::PermitMismatch`], without entering the
    /// handler, unless `permit.call_id == ctx.call_id` and `permit.call_digest == call_digest(call, binding)`.
    ///
    /// # Errors
    ///
    /// `PermitMismatch`; `NotFound` for a tool this registry does not list; the handler's error.
    pub async fn execute(
        &self,
        permit: DispatchPermit,
        call: &ParsedCall,
        binding: &ResourceBinding,
        ctx: &ToolCtx,
    ) -> Result<ToolOutput, ToolError> {
        let digest = Self::call_digest(call, binding);
        // The permit moved in by value: whatever happens next, it cannot be used again.
        if !permit.covers(ctx.call_id, &digest) {
            return Err(ToolError::permit_mismatch());
        }
        self.handler_for(call)?.execute(call, binding, ctx).await
    }

    /// The handler of `call`'s tool, which must be the very spec this registry lists under that name.
    fn handler_for(&self, call: &ParsedCall) -> Result<&Arc<dyn ToolHandler>, ToolError> {
        self.handler(call.tool.name)
            .filter(|h| std::ptr::eq(h.spec(), call.tool))
            .ok_or_else(|| {
                ToolError::new(ToolErrorKind::NotFound, "this tool is not in the catalog")
            })
    }
}

#[cfg(test)]
mod tests;
