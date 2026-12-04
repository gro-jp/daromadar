//! The `/api/v1` data transfer objects, shared with the `daromadar` CLI (spec 09 §1, §7.3).
//!
//! This is the only module the CLI uses. Request bodies refuse unknown keys (a typo is a 422, never ignored);
//! response types accept unknown keys, because changes within v1 are additive (spec 09 §7.1). Ids are lowercase
//! hyphenated UUID strings, times are `*_ms` integers and enums are snake_case strings.
//!
//! At milestone M2 the module holds the shapes of the endpoints the CLI calls (spec 11 §3.4). The SSE decoder and
//! the shapes of later routes arrive with the milestones that build them.

pub mod approvals;
pub mod common;
pub mod error;
pub mod meta;
pub mod runs;

pub use approvals::{
    AlwaysScopeView, ApprovalState, ApprovalSummary, ApprovalView, DecidedView, DecisionKind,
    DecisionRequest, DecisionResult, ObligationView, RUN_AND_ALWAYS_DECISIONS_MILESTONE,
    TribunalVerdictView,
};
pub use common::{
    DEFAULT_PAGE_LIMIT, InvalidDigest, MAX_CURSOR_LEN, MAX_PAGE_LIMIT, Page, Sha256Digest,
};
pub use error::{ApiError, ErrorCode, ErrorEnvelope};
pub use meta::{API_VERSION, HealthStatus, HealthView, MetaResponse};
pub use runs::{
    AnnotationVerdict, AnswerRequest, ArtifactMeta, ArtifactSensitivity, AttemptView, CallState,
    CancelRequest, CreateRun, NotificationView, OpenQuestion, OwnerAnnotationView,
    RUN_DETAIL_NOTIFICATIONS, ReadState, ResponseState, RunDetail, RunStatus, RunSummary, RunUsage,
    Severity, ToolCallView, TranscriptEvent, TranscriptPage, TurnUsage, UnknownRunStatus,
    UsageTotals, WaitView,
};
