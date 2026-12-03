//! LLM-blind secret vault for tijori: envelope encryption, origin pins, typed sinks, TOTP and an output scrubber.
//!
//! The model, and any text that reaches it, works only with opaque handles (`vault://<namespace>/<key>`); plaintext
//! is released only to trusted host code, through a typed sink, after the target has been checked against the
//! secret's pins (spec 04). This crate holds the key hierarchy and slots, the envelope crypto with canonical AAD,
//! the MAC'd secret heads and signed checkpoints, pins, sinks, TOTP, the stream scrubber, the [`VaultStore`] trait
//! with [`MemVaultStore`], and (feature `testkit`) the store contract macro. It does no network, database or
//! process I/O; the feature `fs` adds a file checkpoint store.
#![forbid(unsafe_code)]

#[cfg(feature = "age")]
mod age_crypt;
mod canon;
mod crypto;
mod encode;
mod error;
mod events;
mod ids;
mod inject;
mod kdf;
mod material;
mod mem;
mod pins;
mod records;
mod scrub;
mod secret;
mod sinks;
mod slots;
mod store;
pub mod system;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
mod totp;
mod vault;

#[cfg(feature = "age")]
pub use age_crypt::{AgeIdentity, AgeRecipient, age_decrypt_with, age_encrypt_to};
pub use error::{
    AgeErrorKind, FieldRejectReason, IntegrityWhat, KeychainErrorKind, LimitWhat, PinError,
    QuarantineReason, StoreError, TargetRejectReason, TijoriError, UseGateError,
};
pub use events::{CommitOp, SealMode, UnsealFailReason, UseDenyReason, VaultEvent};
pub use ids::{Handle, HeaderName, HostKeyLabel, ScopeId, SlotId, VaultId};
pub use inject::{
    Clock, EntropySource, IdGen, InlineKdf, KdfRunner, NoGate, NoObserver, UseGate, UseRecord,
    VaultObserver,
};
pub use kdf::{Argon2Params, KdfPolicy};
pub use material::{SecretKind, SecretMaterial, TotpAlgorithm, TotpConfig};
pub use mem::{MemCheckpointStore, MemSnapshot, MemVaultStore};
pub use pins::{PinSpec, SHARED_HOSTING_SUFFIXES, canonical_pin, canonical_pin_with, match_origin};
pub use records::{
    CheckpointRecord, HeadRecord, SealedPayload, VaultRecord, VersionRecord, checkpoint_counter,
};
pub use scrub::{
    EphemeralId, LeakMatch, LeakMatcher, ScopedId, ScopedScrubber, ScopedStream, ScrubConfig,
    ScrubForm, ScrubHit, ScrubOutput, ScrubStream, Scrubber,
};
pub use secret::{SecretBytes, SecretString};
pub use sinks::{
    BasicAuthSink, BrowserFillSink, BrowserFillTarget, EnvDelivery, EnvTarget, EnvVarSink,
    FieldRole, FillDelivery, HeaderDelivery, HttpHeaderSink, HttpTarget, OAuth2RefreshDelivery,
    OAuth2RefreshSink, Sink, TotpDelivery, TotpSink,
};
pub use slots::{
    KeySlotRecord, KeychainBackend, MemKeychain, NewSlot, SlotDescriptor, SlotKind, UnsealInput,
    UnsealOptions,
};
pub use store::{CheckpointStore, CommitBatch, RewrapVersion, VaultStore};
pub use totp::{TotpCode, base32_decode, parse_otpauth, totp_at};
#[cfg(feature = "age")]
pub use vault::{ExportTarget, ImportKey, ImportPolicy, ImportReport, OnConflict};
pub use vault::{
    HandleDescriptor, InitReport, OAuth2Update, PinCheck, PutRequest, RefreshReport, RekeyOptions,
    RekeyReport, UnsealReport, UseRequest, Vault, VaultConfig, VaultDeps, VaultState, VersionMeta,
};

/// The README's example, compiled and run by `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
