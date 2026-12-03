//! Injected dependencies (spec 04 §3): the clock, id generator, entropy, KDF runner, observer and use gate. Domain
//! code never reads the OS clock or random source itself; production implementations live in [`crate::system`],
//! deterministic ones in [`crate::testkit`] (feature `testkit`).

use zeroize::Zeroizing;

use crate::error::{TijoriError, UseGateError};
use crate::events::VaultEvent;
use crate::ids::{Handle, ScopeId};
use crate::kdf::Argon2Params;

/// Wall clock in milliseconds since the Unix epoch.
pub trait Clock: Send + Sync {
    /// Current time in ms since the Unix epoch.
    fn now_ms(&self) -> i64;
}

/// Source of fresh UUIDs (UUIDv7 in production).
pub trait IdGen: Send + Sync {
    /// A new, never-before-returned UUID.
    fn new_id(&self) -> uuid::Uuid;
}

/// Cryptographic randomness for MK, DEKs, nonces, salts and slot keys.
pub trait EntropySource: Send + Sync {
    /// Fills `buf` with random bytes.
    ///
    /// # Errors
    ///
    /// [`TijoriError::Entropy`] when the source fails.
    fn fill(&self, buf: &mut [u8]) -> Result<(), TijoriError>;
}

/// Runs Argon2id. [`InlineKdf`] runs it on the calling thread; hosts supply one that offloads it (for example to
/// `tokio::task::spawn_blocking`) so the async runtime is not blocked.
#[async_trait::async_trait]
pub trait KdfRunner: Send + Sync {
    /// Argon2id v0x13, 32-byte output, over `passphrase` with `params` (salt included).
    ///
    /// # Errors
    ///
    /// [`TijoriError::KdfParamsOutOfBounds`] when the primitive refuses the parameters.
    async fn argon2id(
        &self,
        params: &Argon2Params,
        passphrase: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, TijoriError>;
}

/// Runs Argon2id inline on the calling thread.
#[derive(Debug, Clone, Copy, Default)]
pub struct InlineKdf;

#[async_trait::async_trait]
impl KdfRunner for InlineKdf {
    async fn argon2id(
        &self,
        params: &Argon2Params,
        passphrase: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, TijoriError> {
        crate::crypto::argon2id(
            params.m_kib,
            params.t_cost,
            params.p_cost,
            &params.salt,
            passphrase,
        )
    }
}

/// Receives vault events. Must not block; not a durability point (use [`UseGate`] for that).
pub trait VaultObserver: Send + Sync {
    /// One event.
    fn on_event(&self, ev: &VaultEvent);
}

/// An observer that drops every event.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoObserver;

impl VaultObserver for NoObserver {
    fn on_event(&self, _ev: &VaultEvent) {}
}

/// What the vault is about to release, passed to the host's durability gate (spec 04 §11.2 step 9, §12.8).
#[derive(Debug, Clone, Copy)]
pub struct UseRecord<'a> {
    /// Scope of the secret.
    pub scope: &'a ScopeId,
    /// Handle of the secret.
    pub handle: &'a Handle,
    /// The version the vault delivers (loaded from the verified head).
    pub version: u32,
    /// `Sink::NAME`, or `"leak_scan"`.
    pub sink: &'static str,
    /// `scheme://host:port`, `env:NAME`, or `""` for a leak scan.
    pub target_origin: &'a str,
    /// The host's opaque correlation string.
    pub correlation: Option<&'a str>,
}

/// The host's durability point: awaited on every sink use and on `leak_matcher`, after decryption and before the
/// delivery is built. An `Err` releases nothing.
#[async_trait::async_trait]
pub trait UseGate: Send + Sync {
    /// Records the use durably, or refuses it.
    ///
    /// # Errors
    ///
    /// [`UseGateError`] when the record could not be written; the vault then releases nothing.
    async fn before_use(&self, rec: &UseRecord<'_>) -> Result<(), UseGateError>;
}

/// A gate that always allows (tijori-cli and tests).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoGate;

#[async_trait::async_trait]
impl UseGate for NoGate {
    async fn before_use(&self, _rec: &UseRecord<'_>) -> Result<(), UseGateError> {
        Ok(())
    }
}
