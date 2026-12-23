//! Model provider harnesses for daromadar: vendor CLIs, API providers, routing and quotas (spec 05).
//!
//! `daromadar-providers` runs model turns: it drives the vendor CLIs (`claude` at M2; `codex` and `agy`
//! at M6) through their headless print modes, one subprocess per turn, normalises their streams, usage
//! and rate-limit signals, keeps the provider quota state and routes each turn to a provider. Tool
//! execution is not here: CLI providers reach tools through the daromadar MCP server (spec 16).
//!
//! This part of the crate holds the interfaces and the state that the other M2 crates build on, and the CLI
//! machinery that the Claude adapter runs on:
//!
//! | module | contents (spec 05) |
//! |---|---|
//! | [`types`] | [`TurnRequest`], [`TurnInput`], [`ToolExposure`], [`TurnReceipt`], [`TurnEnd`], [`ProviderError`], [`ProviderErrorClass`], [`LockdownReport`], [`VendorSessionRef`], [`UsageSnapshot`] (§2) |
//! | [`events`] | [`ProviderEvent`], [`ProviderEventSink`], [`WarningCode`], [`InitSnapshot`] (§2.1) |
//! | [`harness`] | [`ProviderHarness`], [`ResumeContext`], [`ResumeVerdict`], [`ProviderCapabilities`], [`LoginStatus`], [`TurnSignal`] (§3.1, §4.9, §14.4) |
//! | [`ports`] | [`ProcessSpawner`], [`TurnDir`], [`ProfileLocks`], [`LogScrubber`], [`ProcessInspector`], [`EnvSecretSource`] (§3.2) |
//! | [`quota`] | [`QuotaWindow`], [`ProviderState`], [`ProviderStatusRow`], [`StatusEvent`], [`transition`], [`effective_state`], [`blocked_until`] (§10) |
//! | [`state`] | [`ProviderStateStore`] (with `certify`), [`ProviderProfileRow`], [`MemProviderStateStore`], [`config_digest`], [`baseline_digest`] (§3.3, §4.4, §4.10) |
//! | [`facts`] | [`ProviderAuditFact`], the audit facts the harness and the store cause (§16) |
//! | [`reports`] | [`SelfTestReport`], [`InitBaseline`] (§4.10) |
//! | [`router`] | [`Router`] (`route` returns a store failure as `Err`, never as a decision), [`decide`] (§12) |
//! | [`router_api`] | [`RouteRequest`], [`RouteNeeds`], [`RouteDecision`], [`SkipReason`], [`Harnesses`] (§12.1) |
//! | [`routing`] | [`RoutingConfig`], its validation errors, the `routing.toml` [`routing::TEMPLATE`] (§11) |
//! | [`terms`] | [`TERMS_QUOTE_SETS`], [`terms_digest`] (§14.4, §15) |
//! | [`error`] | [`StoreError`] |
//! | `contract` | the provider state store contract macro (feature `test-util`) |
//! | [`cli`] | the shared CLI machinery: profiles, environment, turn dir, binary resolution, the spawn sequence with its owning task, framing, the interrupt ladder, timers, the boot reaper (§4) |
//! | [`system`] | `TokioProcessSpawner`, `FsTurnDir`, `FsProfileLocks`, `OsProcessInspector`, `resolve_binary`: the only module that spawns, signals or touches the filesystem (§3.2) |
//! | `fakes` | `ScriptedSpawner`, `MemTurnDir`, `MemProfileLocks`, `FakeProcessInspector`, `PatternLogScrubber`, `TokioClock` (feature `test-util`) |
//!
//! The crate depends on `daromadar-types` only (spec 00 §2 row 27): HTTP, the vault, the audit log and
//! the tool registry reach it through ports, never through crate edges.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod macros;
mod hex;

pub mod cli;
#[cfg(any(test, feature = "test-util"))]
pub mod contract;
pub mod error;
pub mod events;
pub mod facts;
#[cfg(any(test, feature = "test-util"))]
pub mod fakes;
pub mod harness;
pub mod ports;
pub mod quota;
pub mod reports;
pub mod router;
pub mod router_api;
pub mod routing;
pub mod state;
pub mod system;
pub mod terms;
pub mod types;

pub use error::{ParseEnumError, StoreError};
pub use events::{
    DenySource, InitSnapshot, McpServerEntry, ProviderEvent, ProviderEventSink, WarningCode,
};
pub use facts::{AuxPurpose, CertificationVia, LoginEventState, ProviderAuditFact, ViolationPhase};
pub use harness::{
    HealthReport, InterruptKind, LoginDetail, LoginStatus, LoginStatusKind, ProviderCapabilities,
    ProviderHarness, RateLimitSignal, ReplayReason, ResumeContext, ResumeVerdict, SelfTestMode,
    ToolPath, TurnSignal, UsageCapabilities,
};
pub use ports::{
    BinaryIdentity, ChildControl, ChunkScrubber, EntryType, EnvSecretError, EnvSecretSource,
    LockMode, LogScrubber, ProcessIdentity, ProcessInspector, ProcessSpawner, ProfileLockGuard,
    ProfileLocks, Signal, SpawnError, SpawnSpec, SpawnedChild, TurnDir,
};
pub use quota::{
    CooldownPolicy, ProviderState, ProviderStatusRow, QuotaWindow, RateLimitObservation, RlSource,
    RlStatus, StatusEvent, StatusWindow, blocked_until, effective_state, transition,
};
pub use reports::{
    BaselineDifference, ClaudeBaseline, InitBaseline, PluginEntry, SelfTestKind, SelfTestReport,
};
pub use router::{Router, decide};
pub use router_api::{Harnesses, RouteDecision, RouteNeeds, RouteRequest, SkipReason, ToolNeed};
pub use routing::{RoutingConfig, RoutingError, RoutingErrorKind, RoutingErrors};
pub use state::{
    MemProviderStateStore, ProviderProfileRow, ProviderStateStore, baseline_digest, certifies,
    config_digest,
};
pub use terms::{QuoteSet, TERMS_QUOTE_SETS, quote_set, terms_acknowledged, terms_digest};
pub use types::{
    AuthMode, Effort, ExitInfo, InitGateOutcome, InputItem, LockdownPhase, LockdownReport,
    ProviderError, ProviderErrorClass, ProviderKind, SessionDirective, StopFact, StopFacts,
    ToolExposure, ToolStop, TurnAttemptRef, TurnEnd, TurnInput, TurnLimits, TurnReceipt,
    TurnRequest, TurnTimings, UsageScope, UsageSnapshot, VendorSessionRef,
};
