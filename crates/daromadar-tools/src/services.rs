//! The backends handlers reach through [`ToolServices`], and the two ports this crate defines for M2
//! (spec 16 §9, §9.7, §9.8).
//!
//! Ports break dependency cycles (spec 00 §2): [`InteractionService`] is implemented by `daromadar-runtime`
//! (questions and notifications, spec 12 §8.1) and [`ArtifactStore`] by `daromadar-daemon` over spec 13's
//! `artifacts` table and `<data>/artifacts/`.
//!
//! By milestone (spec 16 §9): at M2 [`ToolServices`] holds only what M2 builds. The scrubber arrives with the
//! result-shaping package of M2; `vault` and `schedules` (with the `ScheduleService` port) with
//! `m4-vault-wiring`, `memory` with `m4-memory`, `http` with `m5-egress`, `browser` with `m5-browser` and
//! `sandbox` with `m5-sandbox`. Tests build the struct through the `test_util` builder, so an added field does
//! not touch them.

use crate::config::ToolsConfig;
use daromadar_types::dispatch::TurnBinding;
use daromadar_types::{ArtifactId, CallId, NotificationId, RunId, TaintSet, WorkspaceId};
use std::fmt;
use std::sync::Arc;

/// The backends of the handlers, passed by the daemon when it builds the registry.
#[derive(Clone)]
pub struct ToolServices {
    /// Questions and notifications (spec 16 §9.7), implemented by the runtime.
    pub interaction: Arc<dyn InteractionService>,
    /// Artifact storage (spec 16 §9.8), implemented by the daemon.
    pub artifacts: Arc<dyn ArtifactStore>,
    /// The tool settings.
    pub cfg: ToolsConfig,
}

impl fmt::Debug for ToolServices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolServices")
            .field("interaction", &"dyn InteractionService")
            .field("artifacts", &"dyn ArtifactStore")
            .field("cfg", &self.cfg)
            .finish()
    }
}

/// An `ask_user` question as the handler hands it to the runtime (the tool's arguments, spec 16 §5.4.28).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// The question text (1 to 4 000 characters).
    pub question: String,
    /// Suggested answers shown as buttons (at most 6).
    pub options: Vec<String>,
    /// Whether the owner may answer in free text.
    pub allow_free_text: bool,
}

/// A `notify_user` notification (the tool's arguments, spec 16 §5.4.29).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// The message (1 to 4 000 characters).
    pub message: String,
    /// An optional title (at most 200 characters).
    pub title: Option<String>,
    /// The level.
    pub level: NoticeLevel,
}

/// The `notify_user` `level` values.
#[derive(
    Copy, Clone, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    /// `info` (the default).
    #[default]
    Info,
    /// `success`.
    Success,
    /// `warning`.
    Warning,
    /// `error`.
    Error,
}

impl NoticeLevel {
    /// The stored string.
    pub const fn as_str(self) -> &'static str {
        match self {
            NoticeLevel::Info => "info",
            NoticeLevel::Success => "success",
            NoticeLevel::Warning => "warning",
            NoticeLevel::Error => "error",
        }
    }
}

/// What [`InteractionService::ask`] did.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AskOutcome {
    /// The question is stored; the run will wait on `answer:<notification_id>`.
    Sent(NotificationId),
    /// The turn already has this question; nothing was stored for this call (spec 12 D-89).
    TurnHasQuestion(NotificationId),
}

/// A definite failure of an interaction call: nothing was stored (spec 16 §9.7).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum InteractionError {
    /// The run or its attempt is no longer live.
    #[error("the run is no longer live")]
    NotLive,
    /// The store could not be reached; nothing was stored.
    #[error("the notification store is unavailable")]
    Unavailable,
}

/// Questions and notifications to the owner (spec 16 §9.7). Implemented by `daromadar-runtime`.
#[async_trait::async_trait]
pub trait InteractionService: Send + Sync {
    /// Inserts the `daromadar.notifications` row (kind `question`, deduplicated by `source_call_id`, spec 13),
    /// pauses the attempt of an in-turn call (spec 12) and returns its `NotificationId`; the run then waits on
    /// `answer:<notification_id>`. A turn has one question: a different call of a turn that has one gets
    /// [`AskOutcome::TurnHasQuestion`] and nothing is stored for it. The same transaction ends the call
    /// `executing → done` with `result::question_sent(id)`, so the dispatcher makes no `Done` transition for it.
    /// The implementation repeats the store call on an unclear answer: an `Err` means that no question is stored
    /// (spec 12 §8.1).
    async fn ask(
        &self,
        b: &TurnBinding,
        call_id: CallId,
        q: Question,
    ) -> Result<AskOutcome, InteractionError>;

    /// Inserts a notification (deduplicated by title, message and level within the run); returns its id and
    /// whether it was created.
    async fn notify(
        &self,
        b: &TurnBinding,
        call_id: CallId,
        n: Notice,
    ) -> Result<(NotificationId, bool), InteractionError>;
}

/// The trust of an artifact's content (spec 16 §9.8: `Trusted` → `normal`, `Untrusted` → `untrusted`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum Trust {
    /// Daemon-generated or owner content (`sensitivity = normal`).
    #[default]
    Trusted,
    /// Content from an untrusted source (`sensitivity = untrusted`); wrapped when read back.
    Untrusted,
}

/// A new artifact (spec 16 §9.8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewArtifact {
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// The run that owns it.
    pub run_id: RunId,
    /// The call it came from (`source_call_id`).
    pub call_id: Option<CallId>,
    /// The result field it holds (`label` = `"<tool>.<field>"`), or `receipt` for context assembly.
    pub field: Option<String>,
    /// The media type without parameters (spilled text: `text/plain`).
    pub media_type: String,
    /// The content's trust.
    pub trust: Trust,
    /// The taint the content carries; added to the run that reads it.
    pub taint: TaintSet,
}

/// What [`ArtifactStore::meta`] returns: the columns of spec 13's `artifacts` row that the handlers use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactMeta {
    /// The artifact.
    pub artifact_id: ArtifactId,
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// The run that owns it (`None` for artifacts outside a run).
    pub run_id: Option<RunId>,
    /// The call it came from.
    pub call_id: Option<CallId>,
    /// `mime`.
    pub media_type: String,
    /// The size in bytes.
    pub size_bytes: u64,
    /// `sensitivity`, as trust.
    pub trust: Trust,
    /// `taint`.
    pub taint: TaintSet,
    /// `label`.
    pub label: Option<String>,
    /// When it was stored.
    pub created_at_ms: i64,
    /// When it expires, if it does.
    pub expires_at_ms: Option<i64>,
    /// When it was deleted, if it was.
    pub deleted_at_ms: Option<i64>,
}

/// A window of an artifact's text, counted in Unicode scalar values (spec 16 §5.4.30).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharSlice {
    /// The characters of the window.
    pub text: String,
    /// The window's first character offset.
    pub offset: u64,
    /// The artifact's length in characters.
    pub total_chars: u64,
}

/// One search hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// The character offset of the hit.
    pub offset: u64,
    /// The surrounding characters.
    pub context: String,
}

/// Why an artifact call failed. Carries no content.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum ArtifactError {
    /// No such artifact in this workspace.
    #[error("the artifact does not exist")]
    NotFound,
    /// The artifact is not UTF-8 text.
    #[error("the artifact is not text")]
    NotText,
    /// The store could not be reached.
    #[error("the artifact store is unavailable")]
    Unavailable,
}

/// Artifact storage (spec 16 §9.8). Implemented by `daromadar-daemon`; a `MemArtifactStore` for tests arrives
/// with the result-shaping package.
#[async_trait::async_trait]
pub trait ArtifactStore: Send + Sync {
    /// Stores `bytes` under `meta`; returns the new id.
    async fn put(&self, meta: NewArtifact, bytes: Vec<u8>) -> Result<ArtifactId, ArtifactError>;
    /// The artifact's metadata; `NotFound` across workspaces.
    async fn meta(&self, ws: WorkspaceId, id: ArtifactId) -> Result<ArtifactMeta, ArtifactError>;
    /// The newest live artifact (not deleted, not past `expires_at_ms`) of this call and field (spec 12 §11.5).
    async fn find_by_call(
        &self,
        ws: WorkspaceId,
        call_id: CallId,
        field: &str,
    ) -> Result<Option<ArtifactId>, ArtifactError>;
    /// `limit` characters from character `offset`.
    async fn read_chars(
        &self,
        ws: WorkspaceId,
        id: ArtifactId,
        offset: u64,
        limit: u32,
    ) -> Result<CharSlice, ArtifactError>;
    /// Up to `max` offsets of `needle` from character `from` on, each with `ctx_chars` characters of context.
    async fn search(
        &self,
        ws: WorkspaceId,
        id: ArtifactId,
        needle: &str,
        from: u64,
        max: u32,
        ctx_chars: u32,
    ) -> Result<Vec<Match>, ArtifactError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_levels() {
        for (level, name) in [
            (NoticeLevel::Info, "info"),
            (NoticeLevel::Success, "success"),
            (NoticeLevel::Warning, "warning"),
            (NoticeLevel::Error, "error"),
        ] {
            assert_eq!(level.as_str(), name);
            assert_eq!(serde_json::to_value(level).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<NoticeLevel>(name.into()).unwrap(),
                level
            );
        }
        assert_eq!(NoticeLevel::default(), NoticeLevel::Info);
        assert_eq!(Trust::default(), Trust::Trusted);
    }

    #[test]
    fn error_texts_carry_no_content() {
        assert_eq!(
            InteractionError::NotLive.to_string(),
            "the run is no longer live"
        );
        assert_eq!(
            InteractionError::Unavailable.to_string(),
            "the notification store is unavailable"
        );
        assert_eq!(
            ArtifactError::NotFound.to_string(),
            "the artifact does not exist"
        );
        assert_eq!(
            ArtifactError::NotText.to_string(),
            "the artifact is not text"
        );
        assert_eq!(
            ArtifactError::Unavailable.to_string(),
            "the artifact store is unavailable"
        );
    }
}
