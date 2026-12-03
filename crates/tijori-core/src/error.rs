//! Errors (spec 04 §20). Every `Display` and `Debug` contains at most a handle, scope, sink name, kind name, target
//! origin, version numbers and reason codes; never secret material, URL paths or queries (spec 14 INV-02).

use std::fmt;

use crate::ids::Handle;

/// Why a vault is quarantined (spec 04 §5).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum QuarantineReason {
    /// The checkpoint is ahead of the database, or at the same counter with other digests.
    RollbackDetected,
    /// No checkpoint file.
    CheckpointMissing,
    /// The checkpoint does not decode or its signature does not verify.
    CheckpointInvalid,
    /// The vault row MAC, the heads digest or the checkpoint key does not verify.
    VaultMacInvalid,
    /// A head MAC does not verify.
    HeadMacInvalid,
    /// A key slot of an unknown kind.
    UnknownSlot,
    /// The slot set differs from the MAC'd `slots_digest`.
    SlotSetChanged,
}

impl QuarantineReason {
    /// Stable snake_case code.
    pub fn code(self) -> &'static str {
        match self {
            Self::RollbackDetected => "rollback_detected",
            Self::CheckpointMissing => "checkpoint_missing",
            Self::CheckpointInvalid => "checkpoint_invalid",
            Self::VaultMacInvalid => "vault_mac_invalid",
            Self::HeadMacInvalid => "head_mac_invalid",
            Self::UnknownSlot => "unknown_slot",
            Self::SlotSetChanged => "slot_set_changed",
        }
    }
}

/// Why a pin was refused at creation (spec 04 §10.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PinError {
    /// Not a URL, or not an `env:` pin.
    Unparseable,
    /// A scheme other than `https` (or `http` under `insecure_loopback`).
    Scheme,
    /// `http` for anything but a loopback IP literal with `insecure_loopback`.
    InsecureScheme,
    /// Userinfo in the URL.
    Userinfo,
    /// A query or fragment.
    QueryOrFragment,
    /// A host ending in a dot.
    TrailingDot,
    /// No host.
    NoHost,
    /// A path prefix containing `%2f` or `%5c`.
    EncodedSlash,
    /// `*` anywhere except a leading `*.` label.
    WildcardPosition,
    /// A wildcard without `allow_subdomains`.
    WildcardNotAllowed,
    /// A wildcard with a path prefix.
    WildcardWithPath,
    /// A wildcard over an IP literal.
    WildcardOnIp,
    /// A wildcard whose base is too broad (`*`, `*.com`, `*.co.uk`).
    WildcardTooBroad,
    /// A wildcard over a shared-hosting suffix.
    SharedHostingSuffix,
    /// An `env:` pin name that does not match `^[A-Z_][A-Z0-9_]{0,127}$`.
    EnvName,
    /// More than 16 pins.
    TooManyPins,
    /// No pins.
    NoPins,
}

/// Why a use target was refused before pin matching (spec 04 §10.2 steps 1–5).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TargetRejectReason {
    /// Not a WHATWG URL.
    Unparseable,
    /// Userinfo present.
    Userinfo,
    /// Not `https` or `http`.
    Scheme,
    /// No host.
    NoHost,
    /// A host ending in a dot.
    TrailingDot,
    /// An `EnvTarget` name that is not a valid variable name.
    EnvName,
}

/// Why a browser fill target was refused (spec 04 §11.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldRejectReason {
    /// An ancestor frame has another scheme, host or port than the frame.
    AncestorOrigin,
    /// The form action does not parse or matches no origin pin.
    FormAction,
    /// The submit override does not parse or matches no origin pin.
    SubmitOverride,
    /// A `javascript:` form action or submit override.
    JavascriptAction,
    /// The input type does not fit the field role.
    InputType,
    /// The field role does not fit the sink (Otp only for `TotpSink`).
    RoleSink,
}

/// What failed an integrity check (spec 04 §5, §11.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IntegrityWhat {
    /// The slot binding (age slot ids, slot params).
    SlotBinding,
    /// The wrapped DEK did not open under the expected AAD.
    DekWrap,
    /// The payload did not open, or its material does not decode or fit its kind.
    Payload,
    /// The version row is missing, destroyed or below `min_version`.
    VersionRow,
    /// A head MAC.
    HeadMac,
    /// The vault row MAC or digests.
    VaultMac,
    /// The wrapped host root.
    HostRoot,
    /// The key slot set differs from the MAC'd digest.
    SlotSet,
    /// The checkpoint is missing, invalid, or signed by an unexpected key.
    Checkpoint,
}

/// Which limit was exceeded (spec 04 §20).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LimitWhat {
    /// The global scrub set would exceed `max_patterns`.
    ScrubPatterns,
    /// More than 16 slots, or a change that would leave none.
    Slots,
    /// Pins per version.
    Pins,
    /// A label longer than its limit.
    Label,
    /// The material encoding or an `Opaque` value is too large.
    Material,
    /// A correlation string longer than 128 bytes.
    Correlation,
    /// A scoped scrubber label.
    ScopedLabel,
    /// A scoped pattern outside 4..=1024 bytes.
    ScopedPatternLength,
    /// More than 64 live scoped patterns.
    ScopedPatterns,
    /// A scoped pattern that has already expired.
    ScopedPatternExpired,
    /// A leak-scan value outside 4..=65,536 bytes.
    LeakValueLength,
}

/// Keychain failure classes; no OS message text, which may echo item data (spec 04 §4.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeychainErrorKind {
    /// The keychain is locked.
    Locked,
    /// Access was denied.
    AccessDenied,
    /// No keychain (also `VaultDeps.keychain = None`).
    Unavailable,
    /// Any other platform error.
    Platform,
}

/// age failure classes (spec 04 §17.2; the `age` feature is not built in this crate version).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AgeErrorKind {
    /// Not an `age1…` recipient.
    InvalidRecipient,
    /// A plugin recipient.
    PluginRecipient,
    /// An SSH recipient.
    UnsupportedRecipient,
    /// Not exactly one `AGE-SECRET-KEY-1…` line.
    InvalidIdentity,
    /// A plugin identity.
    PluginIdentity,
    /// No stanza the identity opens.
    NoMatchingIdentity,
    /// Malformed header or header MAC failure.
    Header,
    /// A payload chunk failed authentication, or truncation or trailing data.
    Payload,
    /// Reader or writer failure (kind only).
    Io(std::io::ErrorKind),
}

/// Store errors (spec 04 §14). Strings never contain row bytes.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The stored counter is not the expected one.
    #[error("counter mismatch (actual {actual})")]
    CounterMismatch {
        /// The counter in the store.
        actual: u64,
    },
    /// The vault already exists.
    #[error("already exists")]
    AlreadyExists,
    /// A version row already exists.
    #[error("duplicate version")]
    DuplicateVersion,
    /// No such vault.
    #[error("not found")]
    NotFound,
    /// A precondition or invariant of the batch failed.
    #[error("corrupt: {0}")]
    Corrupt(String),
    /// The backend failed.
    #[error("backend: {0}")]
    Backend(String),
}

/// The error type of every tijori operation (spec 04 §20).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TijoriError {
    /// No vault row yet.
    #[error("vault not initialized")]
    Uninitialized,
    /// `init` on an existing vault.
    #[error("vault already initialized")]
    AlreadyInitialized,
    /// The vault is sealed.
    #[error("vault sealed")]
    Sealed,
    /// The vault is quarantined.
    #[error("vault quarantined: {}", .0.code())]
    Quarantined(QuarantineReason),
    /// No slot opened.
    #[error("bad credential")]
    BadCredential,
    /// Too many failed unseal attempts.
    #[error("unseal throttled; retry after {retry_after_ms} ms")]
    UnsealThrottled {
        /// Milliseconds until the next attempt is accepted.
        retry_after_ms: u64,
    },
    /// Argon2id parameters outside the policy's range.
    #[error("KDF parameters out of bounds")]
    KdfParamsOutOfBounds,
    /// A handle that does not match the handle grammar.
    #[error("invalid handle")]
    InvalidHandle,
    /// A host key label that does not match its grammar.
    #[error("invalid host key label")]
    InvalidHostKeyLabel,
    /// A pin refused at creation.
    #[error("invalid pin: {0:?}")]
    InvalidPin(PinError),
    /// No such secret.
    #[error("not found")]
    NotFound,
    /// A live secret with this handle exists.
    #[error("already exists")]
    AlreadyExists,
    /// The secret was deleted.
    #[error("tombstoned")]
    Tombstoned,
    /// The secret kind cannot be used with this sink.
    #[error("kind {kind} cannot be used with sink {sink}")]
    KindMismatch {
        /// Kind name.
        kind: &'static str,
        /// Sink name.
        sink: &'static str,
    },
    /// The target was refused before pin matching.
    #[error("target rejected ({reason:?}) for origin {target_origin:?}")]
    TargetRejected {
        /// Why.
        reason: TargetRejectReason,
        /// `scheme://host:port` of the target, or empty when it did not parse.
        target_origin: String,
    },
    /// No pin matches the target.
    #[error("no pin of {} matches origin {target_origin:?} (sink {})", handle.as_ref().map_or("-", Handle::as_str), sink.unwrap_or("-"))]
    PinViolation {
        /// The handle, when known.
        handle: Option<Handle>,
        /// The sink, when known.
        sink: Option<&'static str>,
        /// `scheme://host:port` (or `env:NAME`) of the target.
        target_origin: String,
    },
    /// A browser fill target failed a frame, form or field check.
    #[error("field rejected ({reason:?})")]
    FieldRejected {
        /// Why.
        reason: FieldRejectReason,
    },
    /// The WebLogin secret has no TOTP configuration.
    #[error("no TOTP configured")]
    NoTotp,
    /// The OAuth2 access token is absent or expired.
    #[error("access token expired")]
    AccessTokenExpired,
    /// The current version is not the expected one.
    #[error("version conflict (current {current})")]
    VersionConflict {
        /// The current version.
        current: u32,
    },
    /// An integrity check failed.
    #[error("integrity check failed: {0:?}")]
    Integrity(IntegrityWhat),
    /// The checkpoint for the current counter is not written.
    #[error("checkpoint lagging")]
    CheckpointLagging,
    /// The host's use gate refused; nothing was released.
    #[error("audit unavailable")]
    AuditUnavailable,
    /// A limit was exceeded.
    #[error("limit exceeded: {0:?}")]
    Limits(LimitWhat),
    /// An unsupported operation or input.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// The operation needs a feature this build lacks.
    #[error("feature disabled: {0}")]
    FeatureDisabled(&'static str),
    /// The entropy source failed.
    #[error("entropy source failed")]
    Entropy,
    /// A keychain operation failed.
    #[error("keychain: {0:?}")]
    Keychain(KeychainErrorKind),
    /// An age operation failed.
    #[error("age: {0:?}")]
    Age(AgeErrorKind),
    /// The store failed.
    #[error("store: {0}")]
    Store(StoreError),
    /// An input that fails validation (header names, TOTP parameters, base32, labels); the text is a fixed reason,
    /// never the input.
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
}

impl From<StoreError> for TijoriError {
    fn from(e: StoreError) -> Self {
        TijoriError::Store(e)
    }
}

impl From<PinError> for TijoriError {
    fn from(e: PinError) -> Self {
        TijoriError::InvalidPin(e)
    }
}

/// Error of the injected `UseGate`; carries no text (spec 04 §3).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct UseGateError;

impl fmt::Display for UseGateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("use gate refused")
    }
}

impl std::error::Error for UseGateError {}
