//! What the ledger stores for a call: [`StoredResult`] (spec 16 §6.1, spec 12 `tool_calls.result`).
//!
//! Results are stored unwrapped, with the spans of untrusted strings recorded beside them, and wrapped only on
//! the way out. A stored result never contains untrusted markers. The renderer (`render_wire`), the shaper and
//! the three scrub passes arrive with the result-shaping package of M2.

use daromadar_types::dispatch::{ResultStatus, TurnEffect};
use daromadar_types::{ArtifactId, NotificationId, TaintSet};

/// The stored form of a result.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StoredResult {
    /// The tool name.
    pub tool: String,
    /// The outcome class.
    pub status: ResultStatus,
    /// MCP `isError`.
    pub is_error: bool,
    /// Scrubbed, shaped, without untrusted markers; always an object with the key `status`.
    pub structured: serde_json::Map<String, serde_json::Value>,
    /// Which strings of `structured` are untrusted.
    pub untrusted: Vec<UntrustedSpan>,
    /// Images are re-read from these artifacts, never stored inline.
    pub image_artifacts: Vec<ArtifactId>,
    /// The taint this result adds to the run.
    pub taint_added: TaintSet,
    /// What the result does to the turn.
    pub turn_effect: Option<TurnEffect>,
}

/// One untrusted string inside `structured`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct UntrustedSpan {
    /// RFC 6901 pointer, e.g. `/body` or `/items/3/text`.
    pub pointer: String,
    /// Where the text came from.
    pub source: UntrustedSource,
}

/// The `source` attribute of an untrusted wrapper (spec 16 §6.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UntrustedSource {
    /// An HTTP response.
    Http,
    /// A browser page.
    Browser,
    /// A quarantined memory.
    Memory,
    /// An untrusted workspace.
    Workspace,
    /// An untrusted artifact.
    Artifact,
    /// A context summary of untrusted history (spec 12 §11 only, never a tool result).
    Summary,
}

impl UntrustedSource {
    /// The `source` attribute value.
    pub const fn as_str(self) -> &'static str {
        match self {
            UntrustedSource::Http => "http",
            UntrustedSource::Browser => "browser",
            UntrustedSource::Memory => "memory",
            UntrustedSource::Workspace => "workspace",
            UntrustedSource::Artifact => "artifact",
            UntrustedSource::Summary => "summary",
        }
    }
}

/// The QUESTION_SENT result of `ask_user` (spec 16 §6.6, §9.7): structured `{status, question_id}`, no taint,
/// `turn_effect = AskedUser`. Pure, so the runtime's `InteractionService::ask` can store it in the transaction that
/// stores the question.
pub fn question_sent(id: NotificationId) -> StoredResult {
    let mut structured = serde_json::Map::new();
    structured.insert("status".into(), ResultStatus::QuestionSent.as_str().into());
    structured.insert("question_id".into(), id.to_string().into());
    StoredResult {
        tool: "ask_user".into(),
        status: ResultStatus::QuestionSent,
        is_error: false,
        structured,
        untrusted: Vec::new(),
        image_artifacts: Vec::new(),
        taint_added: TaintSet::EMPTY,
        turn_effect: Some(TurnEffect::AskedUser { question_id: id }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::SeededIdGen;

    #[test]
    fn question_sent_shape() {
        let id = NotificationId::generate(&SeededIdGen::new(4));
        let stored = question_sent(id);
        assert_eq!(stored.tool, "ask_user");
        assert_eq!(stored.status, ResultStatus::QuestionSent);
        assert!(!stored.is_error);
        assert_eq!(stored.structured["status"], "question_sent");
        assert_eq!(stored.structured["question_id"], id.to_string());
        assert_eq!(stored.structured.len(), 2);
        assert!(stored.untrusted.is_empty() && stored.image_artifacts.is_empty());
        assert_eq!(stored.taint_added, TaintSet::EMPTY);
        assert_eq!(
            stored.turn_effect,
            Some(TurnEffect::AskedUser { question_id: id })
        );
    }

    #[test]
    fn stored_result_round_trips_through_json() {
        let mut stored = question_sent(NotificationId::generate(&SeededIdGen::new(5)));
        stored.untrusted.push(UntrustedSpan {
            pointer: "/body".into(),
            source: UntrustedSource::Http,
        });
        stored.taint_added = TaintSet::HTTP | TaintSet::WEB;
        let json = serde_json::to_value(&stored).unwrap();
        assert_eq!(json["untrusted"][0]["source"], "http");
        assert_eq!(
            serde_json::from_value::<StoredResult>(json).unwrap(),
            stored
        );
    }

    #[test]
    fn untrusted_source_names() {
        for (s, name) in [
            (UntrustedSource::Http, "http"),
            (UntrustedSource::Browser, "browser"),
            (UntrustedSource::Memory, "memory"),
            (UntrustedSource::Workspace, "workspace"),
            (UntrustedSource::Artifact, "artifact"),
            (UntrustedSource::Summary, "summary"),
        ] {
            assert_eq!(s.as_str(), name);
            assert_eq!(serde_json::to_value(s).unwrap(), name);
        }
    }
}
