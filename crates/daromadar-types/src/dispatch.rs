//! Dispatch vocabulary shared by the MCP server, providers, tools and runtime (spec 00 §15.2, spec 16 §4.2, §7.1).
//!
//! Every tool call, whether it arrives over MCP (`daromadar-mcp`) or from an in-process raw-API
//! provider (`daromadar-providers`), goes through the one [`ToolDispatcher`] implemented by
//! `daromadar-runtime`. These crates may not depend on each other, so the trait and its data
//! types live here; `daromadar-tools` re-exports this module.
//!
//! Who implements what:
//!
//! | trait | implemented by | called by |
//! |---|---|---|
//! | [`ToolDispatcher`] | `daromadar-runtime` | `daromadar-mcp`, `api:*` providers |
//! | [`TurnCredentials`] | `daromadar-runtime` | `daromadar-mcp` perimeter (`AuthCache`) |
//! | [`AttemptRevocations`] | `daromadar_mcp::McpAttemptWatch` | `daromadar-runtime`, after each attempt-ending commit |
//!
//! Per-turn bearer tokens ([`McpToken`]) are `dmcp_` + base64url (no padding) of 32 entropy
//! bytes, 48 ASCII characters in all (spec 16 §4.1). Only their SHA-256 ([`TokenHash`]) is
//! stored.
//!
//! ```
//! use daromadar_types::Entropy;
//! use daromadar_types::dispatch::{McpToken, hash_presented};
//! struct Fixed;
//! impl Entropy for Fixed { fn fill(&self, buf: &mut [u8]) { buf.fill(7) } }
//!
//! let (token, hash) = McpToken::generate(&Fixed);
//! assert_eq!(token.expose().len(), 48);
//! assert_eq!(format!("{token:?}"), "dmcp_***");
//! assert_eq!(hash_presented(token.expose()), Some(hash));
//! assert_eq!(hash_presented("Bearer nonsense"), None);
//! ```

use crate::{
    ActorId, ApprovalId, Entropy, NotificationId, ProviderId, RunAttemptRef, RunId, TurnId,
    WorkspaceId, canon, hex,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::fmt;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// The dispatch pipeline (brief §6.1 steps 2–9) for an already-authenticated caller.
#[async_trait::async_trait]
pub trait ToolDispatcher: Send + Sync + 'static {
    /// Runs one tool call. Never panics; every failure is a [`ToolResult`].
    async fn dispatch(&self, req: DispatchRequest) -> ToolResult;
}

/// One tool call handed to the dispatcher.
#[derive(Debug)]
pub struct DispatchRequest {
    /// The turn attempt the call belongs to (from the MCP token or the in-process API turn).
    pub binding: TurnBinding,
    /// The tool name as the client sent it; the dispatcher resolves the catalog entry.
    pub tool: String,
    /// The call arguments (absent params are an empty map).
    pub arguments: serde_json::Map<String, serde_json::Value>,
    /// The vendor's call id, the dedupe key within the turn attempt (brief §6.1 step 3).
    pub vendor_call_id: Option<String>,
    /// Where the call came from.
    pub origin: CallOrigin,
    /// Progress reporting for slow handlers; `None` when the caller has no progress channel.
    pub progress: Option<Arc<dyn ProgressHook>>,
    /// Cancellation of this call (spec 16 §8).
    pub cancel: CancelSignal,
}

/// The turn attempt a call is bound to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TurnBinding {
    /// The workspace of the run.
    pub workspace_id: WorkspaceId,
    /// The actor that owns the run.
    pub actor_id: ActorId,
    /// The run.
    pub run_id: RunId,
    /// The turn attempt row.
    pub turn_id: TurnId,
    /// The turn number within the run.
    pub turn_no: u32,
    /// The 1-based attempt number of the turn.
    pub attempt: u32,
    /// The provider running the turn (`api:*` providers never get MCP tokens).
    pub provider: ProviderId,
}

impl TurnBinding {
    /// The [`RunAttemptRef`] of this binding.
    pub fn attempt_ref(&self) -> RunAttemptRef {
        RunAttemptRef {
            run_id: self.run_id,
            turn_id: self.turn_id,
            attempt: self.attempt,
        }
    }
}

/// Where a tool call came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallOrigin {
    /// Over the daromadar MCP server.
    Mcp {
        /// The protocol era of the request.
        era: McpEra,
        /// The `MCP-Protocol-Version` header, if present.
        protocol_version: Option<String>,
        /// The JSON-RPC request id, as text.
        request_id: String,
    },
    /// From an in-process raw-API provider tool loop.
    Api,
}

/// MCP protocol era (spec 16 §3).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum McpEra {
    /// `initialize`-based revisions (2025-06-18, 2025-11-25).
    Legacy,
    /// Stateless 2026-07-28.
    Modern,
}

/// Why a call was cancelled (spec 16 §8.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CancelReason {
    /// `notifications/cancelled` from the client.
    ClientCancelled,
    /// The client closed the stream (modern era only).
    ClientDisconnected,
    /// The attempt ended or the run was cancelled.
    TokenRevoked,
    /// The server-side `max_call` deadline passed.
    ServerDeadline,
    /// The daemon is shutting down.
    Shutdown,
}

/// A cancellation signal with a reason: a [`CancellationToken`] plus the first reason given.
///
/// ```
/// use daromadar_types::dispatch::{CancelReason, CancelSignal};
/// let signal = CancelSignal::new();
/// let seen_by_handler = signal.clone();
/// signal.cancel(CancelReason::ServerDeadline);
/// signal.cancel(CancelReason::Shutdown); // first reason wins
/// assert!(seen_by_handler.is_cancelled());
/// assert_eq!(seen_by_handler.reason(), Some(CancelReason::ServerDeadline));
/// ```
#[derive(Clone, Debug, Default)]
pub struct CancelSignal {
    token: CancellationToken,
    reason: Arc<OnceLock<CancelReason>>,
}

impl CancelSignal {
    /// A signal that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels with `reason`. The first reason wins; later calls only re-cancel.
    pub fn cancel(&self, reason: CancelReason) {
        // Err means a reason was already set, which is exactly "first reason wins".
        let _ = self.reason.set(reason);
        self.token.cancel();
    }

    /// The reason, once cancelled through [`Self::cancel`].
    pub fn reason(&self) -> Option<CancelReason> {
        self.reason.get().copied()
    }

    /// `true` once cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    /// Completes when the signal is cancelled.
    pub async fn cancelled(&self) {
        self.token.cancelled().await;
    }

    /// The underlying token (for `tokio::select!` with other futures).
    pub fn token(&self) -> &CancellationToken {
        &self.token
    }
}

/// Progress reporting from a running handler.
#[async_trait::async_trait]
pub trait ProgressHook: Send + Sync {
    /// Reports progress. A no-op when the request carried no progress token. Never blocks the
    /// caller.
    async fn progress(&self, elapsed_ms: u64, message: &str);
}

impl fmt::Debug for dyn ProgressHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressHook")
    }
}

/// A [`ProgressHook`] that discards every report.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoProgress;

#[async_trait::async_trait]
impl ProgressHook for NoProgress {
    async fn progress(&self, _elapsed_ms: u64, _message: &str) {}
}

/// A per-turn MCP bearer token (`dmcp_` + base64url of 32 entropy bytes). Zeroed on drop,
/// printed as `dmcp_***`, never serialised. [`McpToken::generate`] is the only constructor.
pub struct McpToken(Zeroizing<String>);

/// SHA-256 of a token's 32 raw bytes: the only form that is stored (`turns.mcp_token_hash`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenHash(pub [u8; 32]);

impl fmt::Debug for TokenHash {
    /// Only the first 8 bytes (the `TokenKey` used in logs).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TokenHash({}…)", hex::encode(&self.0[..8]))
    }
}

impl McpToken {
    /// The token prefix.
    pub const PREFIX: &'static str = "dmcp_";
    /// Length of a token in ASCII characters (5 + 43).
    pub const LEN: usize = 48;
    /// Number of entropy bytes in a token.
    pub const RAW_LEN: usize = 32;

    /// Mints a token from `entropy`; returns it with its hash. The runtime is the only minter.
    pub fn generate(entropy: &dyn Entropy) -> (McpToken, TokenHash) {
        let mut raw = Zeroizing::new([0u8; Self::RAW_LEN]);
        entropy.fill(raw.as_mut_slice());
        // Capacity covers the whole token, so encoding never reallocates (no stray copies).
        let mut text = Zeroizing::new(String::with_capacity(Self::LEN));
        text.push_str(Self::PREFIX);
        URL_SAFE_NO_PAD.encode_string(raw.as_slice(), &mut text);
        let hash = TokenHash(canon::sha256(raw.as_slice()));
        (McpToken(text), hash)
    }

    /// The plaintext token. Used only by the provider adapters' config writers.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for McpToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("dmcp_***")
    }
}

impl fmt::Display for McpToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("dmcp_***")
    }
}

/// Format check, base64url decode and SHA-256 of a presented bearer value. `None` for anything
/// that is not a well-formed `dmcp_` token (wrong length, prefix, alphabet, padding or
/// non-canonical trailing bits).
pub fn hash_presented(presented: &str) -> Option<TokenHash> {
    if presented.len() != McpToken::LEN {
        return None;
    }
    let body = presented.strip_prefix(McpToken::PREFIX)?;
    let mut raw = Zeroizing::new([0u8; McpToken::RAW_LEN]);
    let n = URL_SAFE_NO_PAD
        .decode_slice(body.as_bytes(), raw.as_mut_slice())
        .ok()?;
    (n == McpToken::RAW_LEN).then(|| TokenHash(canon::sha256(raw.as_slice())))
}

/// A turn whose token verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedTurn {
    /// The attempt the token belongs to.
    pub binding: TurnBinding,
    /// The stored token hash.
    pub token_hash: TokenHash,
    /// When the token expires (store clock).
    pub expires_at_ms: i64,
}

/// The credential store could not be reached. Carries no detail by design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the credential store is unavailable")]
pub struct CredentialLookupError;

/// Per-attempt token lookup (spec 16 §4.2).
#[async_trait::async_trait]
pub trait TurnCredentials: Send + Sync + 'static {
    /// `Some` only when the turns row has this hash, its state is `starting`, `running` or
    /// `paused`, `mcp_token_revoked_at_ms` is NULL and the token is unexpired by the store clock.
    /// `now_ms` is the caller's clock for any in-memory cache (`now_ms < expires_at_ms`). A
    /// store failure is `Err`, never `Ok(None)`.
    async fn lookup(
        &self,
        h: &TokenHash,
        now_ms: i64,
    ) -> Result<Option<AuthenticatedTurn>, CredentialLookupError>;
}

/// Revocation callbacks from the runtime to the MCP server (spec 16 §4.3). Called AFTER the
/// commit that ends an attempt or cancels a run. Idempotent and non-blocking.
pub trait AttemptRevocations: Send + Sync + 'static {
    /// The attempt `turn_id` ended (`end_turn`, `abandon_turn`).
    fn attempt_ended(&self, turn_id: TurnId);
    /// The run `run_id` was cancelled (`request_cancel`).
    fn run_ended(&self, run_id: RunId);
}

string_enum! {
    /// The outcome class of a tool result, serialised snake_case into `structured["status"]`.
    pub enum ResultStatus {
        /// The tool ran and succeeded.
        Ok => "ok",
        /// The call needs the owner's approval and has not run.
        PendingApproval => "pending_approval",
        /// The turn is paused; the call was not run.
        Paused => "paused",
        /// Policy, a guardrail or the owner refused the call.
        Denied => "denied",
        /// The call started but its effect is unknown.
        Indeterminate => "indeterminate",
        /// A read-class call timed out and changed nothing.
        TimedOut => "timed_out",
        /// An `ask_user` question was sent.
        QuestionSent => "question_sent",
        /// The vault is sealed; the call was not run.
        VaultSealed => "vault_sealed",
        /// The arguments failed validation before the ledger insert.
        InvalidArguments => "invalid_arguments",
        /// The tool failed.
        Error => "error",
    }
}

/// What a result does to the turn, read by the dispatcher (spec 12).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnEffect {
    /// The turn pauses for this approval.
    PausedForApproval {
        /// The pending approval.
        approval_id: ApprovalId,
    },
    /// The turn ends waiting for the answer to this question.
    AskedUser {
        /// The question (a notification id).
        question_id: NotificationId,
    },
}

/// MIME type of a JPEG image part.
pub const IMAGE_JPEG: &str = "image/jpeg";
/// MIME type of a PNG image part.
pub const IMAGE_PNG: &str = "image/png";

/// An image in a tool result.
#[derive(Clone, PartialEq, Eq)]
pub struct ImagePart {
    /// [`IMAGE_JPEG`] or [`IMAGE_PNG`].
    pub mime_type: &'static str,
    /// The image bytes, base64 (standard alphabet, padded) as MCP expects.
    pub data_base64: String,
}

impl fmt::Debug for ImagePart {
    /// Prints the size, not the data.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePart")
            .field("mime_type", &self.mime_type)
            .field("data_base64_len", &self.data_base64.len())
            .finish()
    }
}

/// One content block of a tool result on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolContent {
    /// A text block.
    Text(String),
    /// An image block.
    Image(ImagePart),
}

/// The wire-ready result every [`ToolDispatcher`] returns (spec 16 §6.1).
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    /// The outcome class.
    pub status: ResultStatus,
    /// MCP `isError`.
    pub is_error: bool,
    /// MCP `structuredContent`: always an object with the key `"status"`; keys are sorted
    /// (spec 16 §6.1).
    pub structured: serde_json::Map<String, serde_json::Value>,
    /// The text mirror or fixed status text; always describes any images too.
    pub text: String,
    /// Images (only `browser_screenshot` returns one).
    pub images: Vec<ImagePart>,
    /// What the result does to the turn.
    pub turn_effect: Option<TurnEffect>,
}

impl ToolResult {
    /// The MCP `content` blocks: the text first, then the images.
    pub fn content(&self) -> Vec<ToolContent> {
        std::iter::once(ToolContent::Text(self.text.clone()))
            .chain(self.images.iter().cloned().map(ToolContent::Image))
            .collect()
    }
}

/// The four MCP tool annotation hints, always explicit (spec 16 §5.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ToolAnnotations {
    /// `readOnlyHint`.
    pub read_only: bool,
    /// `destructiveHint`.
    pub destructive: bool,
    /// `idempotentHint`.
    pub idempotent: bool,
    /// `openWorldHint`.
    pub open_world: bool,
}

/// Whether a tool answers with one JSON body (`Fast`) or an SSE stream (`Slow`) (spec 16 §3.5).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ToolLatency {
    /// One `application/json` body.
    Fast,
    /// `text/event-stream` with keep-alives and progress.
    Slow,
}

/// A catalog entry as plain data, for `initialize` / `tools/list` and `api:*` providers. Built
/// by the daemon from `daromadar_tools::ToolCatalog` (rule R12: the MCP crate never sees
/// `ToolSpec`).
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDescriptor {
    /// The tool name (`^[a-z][a-z0-9_]{0,40}$`).
    pub name: String,
    /// The human-readable title.
    pub title: String,
    /// The model-facing description.
    pub description: String,
    /// The JSON Schema of the arguments (a JSON object).
    pub input_schema: serde_json::Value,
    /// The four hints.
    pub annotations: ToolAnnotations,
    /// JSON or SSE response.
    pub latency: ToolLatency,
}

impl ToolDescriptor {
    /// `true` for [`ToolLatency::Slow`] tools.
    pub fn is_slow(&self) -> bool {
        self.latency == ToolLatency::Slow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IdGen, SeededEntropy, SeededIdGen};
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Polls a future once with a no-op waker (enough for futures that are already ready).
    fn poll_once<F: Future>(f: F) -> Poll<F::Output> {
        let mut cx = Context::from_waker(Waker::noop());
        pin!(f).as_mut().poll(&mut cx)
    }

    fn binding(ids: &dyn IdGen) -> TurnBinding {
        TurnBinding {
            workspace_id: WorkspaceId::generate(ids),
            actor_id: ActorId::generate(ids),
            run_id: RunId::generate(ids),
            turn_id: TurnId::generate(ids),
            turn_no: 3,
            attempt: 2,
            provider: ProviderId::claude(),
        }
    }

    struct Zeros;
    impl Entropy for Zeros {
        fn fill(&self, buf: &mut [u8]) {
            buf.fill(0);
        }
    }

    #[test]
    fn token_format_and_hash() {
        let (token, hash) = McpToken::generate(&SeededEntropy::new(1));
        let text = token.expose();
        assert_eq!(text.len(), McpToken::LEN);
        assert!(text.starts_with("dmcp_"));
        assert!(
            text[5..]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        assert_eq!(hash_presented(text), Some(hash));
        let (other, other_hash) = McpToken::generate(&SeededEntropy::new(2));
        assert_ne!(other.expose(), text);
        assert_ne!(other_hash, hash);
    }

    #[test]
    fn zero_bytes_token_is_the_fixture_placeholder() {
        // spec 11 §9: "dmcp_" + 43 'A' decodes to 32 zero bytes
        let placeholder = format!("dmcp_{}", "A".repeat(43));
        let (token, hash) = McpToken::generate(&Zeros);
        assert_eq!(token.expose(), placeholder);
        assert_eq!(hash, TokenHash(canon::sha256(&[0u8; 32])));
        assert_eq!(hash_presented(&placeholder), Some(hash));
    }

    #[test]
    fn hash_presented_rejects_malformed() {
        let good = format!("dmcp_{}", "A".repeat(43));
        assert!(hash_presented(&good).is_some());
        for bad in [
            String::new(),
            format!("dmcp_{}", "A".repeat(42)),
            format!("dmcp_{}", "A".repeat(44)),
            format!("dmcx_{}", "A".repeat(43)),
            format!("DMCP_{}", "A".repeat(43)),
            format!("dmcp_{}=", "A".repeat(42)),
            format!("dmcp_{}+", "A".repeat(42)),
            format!("dmcp_{}/", "A".repeat(42)),
            // non-canonical: last char carries bits beyond the 32 bytes
            format!("dmcp_{}B", "A".repeat(42)),
            format!("Bearer {}", "A".repeat(41)),
            format!("dmcp_{}é", "A".repeat(41)),
        ] {
            assert_eq!(hash_presented(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn token_never_prints() {
        let (token, hash) = McpToken::generate(&SeededEntropy::new(5));
        assert_eq!(format!("{token:?}"), "dmcp_***");
        assert_eq!(token.to_string(), "dmcp_***");
        let debug = format!("{hash:?}");
        assert!(debug.starts_with("TokenHash(") && debug.ends_with("…)"));
        assert_eq!(debug.len(), "TokenHash(".len() + 16 + "…)".len());
    }

    #[test]
    fn cancel_signal_first_reason_wins() {
        let signal = CancelSignal::new();
        assert!(!signal.is_cancelled());
        assert_eq!(signal.reason(), None);
        assert!(poll_once(signal.cancelled()).is_pending());
        let clone = signal.clone();
        clone.cancel(CancelReason::TokenRevoked);
        signal.cancel(CancelReason::Shutdown);
        assert!(signal.is_cancelled());
        assert_eq!(signal.reason(), Some(CancelReason::TokenRevoked));
        assert!(poll_once(signal.cancelled()).is_ready());
        assert!(signal.token().is_cancelled());
        // a token cancelled directly has no reason
        let direct = CancelSignal::new();
        direct.token().cancel();
        assert!(direct.is_cancelled());
        assert_eq!(direct.reason(), None);
    }

    #[test]
    fn progress_hooks() {
        let hook: Arc<dyn ProgressHook> = Arc::new(NoProgress);
        assert!(poll_once(hook.progress(10, "running")).is_ready());
        assert_eq!(format!("{:?}", &*hook), "ProgressHook");
        let ids = SeededIdGen::new(1);
        let req = DispatchRequest {
            binding: binding(&ids),
            tool: "memory_recall".into(),
            arguments: serde_json::Map::new(),
            vendor_call_id: None,
            origin: CallOrigin::Mcp {
                era: McpEra::Modern,
                protocol_version: Some("2026-07-28".into()),
                request_id: "7".into(),
            },
            progress: Some(hook),
            cancel: CancelSignal::new(),
        };
        let debug = format!("{req:?}");
        assert!(debug.contains("memory_recall") && debug.contains("ProgressHook"));
        assert_ne!(req.origin, CallOrigin::Api);
    }

    #[test]
    fn binding_attempt_ref() {
        let ids = SeededIdGen::new(2);
        let b = binding(&ids);
        let r = b.attempt_ref();
        assert_eq!((r.run_id, r.turn_id, r.attempt), (b.run_id, b.turn_id, 2));
        let auth = AuthenticatedTurn {
            binding: b.clone(),
            token_hash: TokenHash([1; 32]),
            expires_at_ms: 10,
        };
        assert_eq!(auth.clone(), auth);
        assert_eq!(
            CredentialLookupError.to_string(),
            "the credential store is unavailable"
        );
    }

    #[test]
    fn result_content_and_status() {
        let image = ImagePart {
            mime_type: IMAGE_JPEG,
            data_base64: "AAAA".into(),
        };
        let mut structured = serde_json::Map::new();
        structured.insert("status".into(), serde_json::json!(ResultStatus::Ok));
        let result = ToolResult {
            status: ResultStatus::Ok,
            is_error: false,
            structured,
            text: "OK browser_screenshot".into(),
            images: vec![image.clone()],
            turn_effect: None,
        };
        assert_eq!(
            result.content(),
            [
                ToolContent::Text("OK browser_screenshot".into()),
                ToolContent::Image(image.clone())
            ]
        );
        assert_eq!(result.structured["status"], "ok");
        assert_eq!(
            format!("{image:?}"),
            "ImagePart { mime_type: \"image/jpeg\", data_base64_len: 4 }"
        );
        assert_eq!(IMAGE_PNG, "image/png");
        assert_eq!(
            ResultStatus::NAMES,
            [
                "ok",
                "pending_approval",
                "paused",
                "denied",
                "indeterminate",
                "timed_out",
                "question_sent",
                "vault_sealed",
                "invalid_arguments",
                "error"
            ]
        );
    }

    #[test]
    fn turn_effect_serde() {
        let ids = SeededIdGen::new(3);
        let effect = TurnEffect::AskedUser {
            question_id: NotificationId::generate(&ids),
        };
        let json = serde_json::to_value(effect).unwrap();
        assert_eq!(json["kind"], "asked_user");
        assert_eq!(serde_json::from_value::<TurnEffect>(json).unwrap(), effect);
        let paused = TurnEffect::PausedForApproval {
            approval_id: ApprovalId::generate(&ids),
        };
        assert_eq!(
            serde_json::to_value(paused).unwrap()["kind"],
            "paused_for_approval"
        );
    }

    #[test]
    fn descriptor_latency() {
        let mut d = ToolDescriptor {
            name: "http_request".into(),
            title: "HTTP request".into(),
            description: "Send one HTTP request.".into(),
            input_schema: serde_json::json!({"type": "object"}),
            annotations: ToolAnnotations {
                read_only: false,
                destructive: true,
                idempotent: false,
                open_world: true,
            },
            latency: ToolLatency::Slow,
        };
        assert!(d.is_slow());
        d.latency = ToolLatency::Fast;
        assert!(!d.is_slow());
    }
}
