//! The vault (spec 04 §4–§11): key hierarchy, seal state machine, MAC'd heads, signed checkpoints, mutations and
//! the use path.
//!
//! Locking: `inner` (a std mutex) guards the in-memory state and is never held across an `.await`; `writer` (an
//! async mutex) serialises every commit, unseal and refresh. Neither is held while the host's `UseGate` or sink
//! closure runs.

#[cfg(feature = "age")]
mod export;
mod load;
mod rekey;
mod unseal;
mod use_path;
mod write;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use zeroize::Zeroizing;

#[cfg(feature = "age")]
pub use export::{ExportTarget, ImportKey, ImportPolicy, ImportReport, OnConflict};
pub use rekey::{RekeyOptions, RekeyReport};
pub use unseal::{InitReport, RefreshReport, UnsealReport};
pub use use_path::{HandleDescriptor, PinCheck, UseRequest, VersionMeta};
pub use write::{OAuth2Update, PutRequest};

use crate::crypto::{self, Key32};
use crate::error::{IntegrityWhat, QuarantineReason, TijoriError};
use crate::events::{SealMode, VaultEvent};
use crate::ids::{Handle, HostKeyLabel, ScopeId, VaultId};
use crate::inject::{Clock, EntropySource, IdGen, KdfRunner, UseGate, VaultObserver};
use crate::kdf::KdfPolicy;
use crate::records::{HeadRecord, VaultRecord};
use crate::scrub::{ScrubConfig, Scrubber};
use crate::slots::{KeySlotRecord, KeychainBackend, SlotDescriptor};
use crate::store::{CheckpointStore, VaultStore};

/// Vault configuration (spec 04 §20).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultConfig {
    /// `None`: the store's only vault, or a new one at `init`.
    pub vault_id: Option<VaultId>,
    /// Argon2 parameter policy.
    pub kdf_policy: KdfPolicy,
    /// When a checkpoint write fails, refuse further mutations until one succeeds.
    pub require_checkpoint: bool,
    /// Appended to the built-in shared-hosting suffix list.
    pub extra_shared_suffixes: Vec<String>,
    /// Scrubber limits.
    pub scrub: ScrubConfig,
    /// Consecutive failures before the unseal backoff starts.
    pub unseal_backoff_after: u32,
}

impl Default for VaultConfig {
    fn default() -> Self {
        VaultConfig {
            vault_id: None,
            kdf_policy: KdfPolicy::Standard,
            require_checkpoint: true,
            extra_shared_suffixes: Vec::new(),
            scrub: ScrubConfig::default(),
            unseal_backoff_after: 5,
        }
    }
}

/// Injected dependencies (spec 04 §20).
#[derive(Clone)]
pub struct VaultDeps {
    /// Vault rows.
    pub store: Arc<dyn VaultStore>,
    /// The checkpoint authority.
    pub checkpoints: Arc<dyn CheckpointStore>,
    /// Clock.
    pub clock: Arc<dyn Clock>,
    /// Entropy for keys, nonces and salts.
    pub entropy: Arc<dyn EntropySource>,
    /// Id generator.
    pub ids: Arc<dyn IdGen>,
    /// Argon2id runner.
    pub kdf: Arc<dyn KdfRunner>,
    /// `None`: keychain slots fail with `Keychain(Unavailable)`.
    pub keychain: Option<Arc<dyn KeychainBackend>>,
    /// Event observer.
    pub observer: Arc<dyn VaultObserver>,
    /// The host's durability gate.
    pub use_gate: Arc<dyn UseGate>,
}

impl std::fmt::Debug for VaultDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VaultDeps {{ keychain: {} }}", self.keychain.is_some())
    }
}

/// The public state (spec 04 §5).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VaultState {
    /// No vault row.
    Uninitialized,
    /// Keys not in memory.
    Sealed,
    /// Keys in memory.
    Unsealed,
    /// An integrity or rollback check failed; keys dropped.
    Quarantined(QuarantineReason),
}

/// The key hierarchy in memory; every buffer is zeroized on drop.
pub(crate) struct Keys {
    pub mk: Key32,
    pub kwk: Key32,
    pub hmk: Key32,
    pub csk: Key32,
    pub host_root: Key32,
}

impl Keys {
    pub(crate) fn derive(mk: Key32, vault: &VaultId, host_root: Key32) -> Keys {
        Keys {
            kwk: crypto::derive(&mk, &vault.0, "dek-wrap"),
            hmk: crypto::derive(&mk, &vault.0, "head-mac"),
            csk: crypto::derive(&mk, &vault.0, "checkpoint-sign"),
            mk,
            host_root,
        }
    }

    pub(crate) fn checkpoint_pubkey(&self) -> [u8; 32] {
        crypto::ed25519_public(&self.csk)
    }
}

/// Verified metadata of a current version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    pub version: u32,
    pub kind: u8,
    pub kind_param: String,
    pub pins: Vec<String>,
    pub label: String,
    pub created_at_ms: i64,
}

pub(crate) type Key = (ScopeId, Handle);

/// The unsealed state.
pub(crate) struct Live {
    pub keys: Arc<Keys>,
    pub vault: VaultRecord,
    pub slots: Vec<KeySlotRecord>,
    pub heads: BTreeMap<Key, HeadRecord>,
    pub meta: BTreeMap<Key, Meta>,
    pub corrupt: BTreeSet<Key>,
    /// Counter of the last checkpoint known written.
    pub checkpoint_written: u64,
    /// A commit of this process succeeded but the reload after it failed: `meta`, `corrupt` and the scrubber may
    /// lag the rows, so the next `sync` reloads even though the counters agree.
    pub stale: bool,
}

pub(crate) enum State {
    Uninitialized,
    Sealed,
    Quarantined(QuarantineReason),
    Unsealed(Box<Live>),
}

pub(crate) struct Inner {
    pub vault_id: Option<VaultId>,
    pub state: State,
    pub failures: u32,
    pub last_failure_ms: i64,
}

/// AEAD operation counters (instrumentation for the use-path order tests).
#[derive(Debug, Default)]
pub(crate) struct AeadStats {
    pub dek_unwraps: AtomicU64,
    pub payload_decrypts: AtomicU64,
}

/// An LLM-blind vault.
///
/// Plaintext leaves it only through a typed sink inside `use_secret`'s closure. The one plaintext-returning
/// method, `reveal`, exists only with the feature `reveal`, which only the standalone `tijori` CLI enables
/// (spec 04 §11.1). Without it, this does not compile:
#[cfg_attr(
    not(feature = "reveal"),
    doc = "```compile_fail\nasync fn f(v: &tijori_core::Vault, h: &tijori_core::Handle) {\n    let _ = v.reveal(tijori_core::ScopeId::DEFAULT, h, \"pass\".into()).await;\n}\n```"
)]
#[cfg_attr(feature = "reveal", doc = "(With the feature on, it does.)")]
pub struct Vault {
    cfg: VaultConfig,
    deps: VaultDeps,
    inner: Mutex<Inner>,
    writer: tokio::sync::Mutex<()>,
    scrubber: Scrubber,
    stats: AeadStats,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vault {{ state: {:?} }}", self.state())
    }
}

impl Vault {
    /// Opens a vault handle. Reads the vault row only; the vault starts `Sealed` (row present) or `Uninitialized`.
    ///
    /// # Errors
    ///
    /// `Store(_)`; `Unsupported` when `vault_id` is `None` and the store holds several vaults.
    pub async fn open(cfg: VaultConfig, deps: VaultDeps) -> Result<Self, TijoriError> {
        let vault_id = match cfg.vault_id {
            Some(id) => Some(id),
            None => {
                let ids = deps.store.list_vaults().await?;
                match ids.as_slice() {
                    [] => None,
                    [one] => Some(*one),
                    _ => {
                        return Err(TijoriError::Unsupported(
                            "several vaults in the store: set vault_id",
                        ));
                    }
                }
            }
        };
        let state = match vault_id {
            Some(id) if deps.store.load_vault(id).await?.is_some() => State::Sealed,
            _ => State::Uninitialized,
        };
        let scrubber = Scrubber::new(deps.clock.clone(), deps.observer.clone(), cfg.scrub.clone());
        Ok(Vault {
            cfg,
            deps,
            inner: Mutex::new(Inner {
                vault_id,
                state,
                failures: 0,
                last_failure_ms: 0,
            }),
            writer: tokio::sync::Mutex::new(()),
            scrubber,
            stats: AeadStats::default(),
        })
    }

    pub(crate) fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn emit(&self, ev: VaultEvent) {
        self.deps.observer.on_event(&ev);
    }

    pub(crate) fn now(&self) -> i64 {
        self.deps.clock.now_ms()
    }

    /// The current state.
    pub fn state(&self) -> VaultState {
        match &self.inner().state {
            State::Uninitialized => VaultState::Uninitialized,
            State::Sealed => VaultState::Sealed,
            State::Quarantined(r) => VaultState::Quarantined(*r),
            State::Unsealed(_) => VaultState::Unsealed,
        }
    }

    /// The vault id, once known.
    pub fn vault_id(&self) -> Option<VaultId> {
        self.inner().vault_id
    }

    /// The vault's global scrubber (it keeps the vault's clock for expiry).
    pub fn scrubber(&self) -> Scrubber {
        self.scrubber.clone()
    }

    /// The configuration.
    pub fn config(&self) -> &VaultConfig {
        &self.cfg
    }

    /// The error for a state other than Unsealed.
    pub(crate) fn state_error(state: &State) -> TijoriError {
        match state {
            State::Uninitialized => TijoriError::Uninitialized,
            State::Sealed => TijoriError::Sealed,
            State::Quarantined(r) => TijoriError::Quarantined(*r),
            State::Unsealed(_) => TijoriError::Unsupported("vault is unsealed"),
        }
    }

    /// Runs `f` on the unsealed state, or returns the state's error.
    pub(crate) fn with_live<R>(&self, f: impl FnOnce(&Live) -> R) -> Result<R, TijoriError> {
        let inner = self.inner();
        match &inner.state {
            State::Unsealed(l) => Ok(f(l)),
            s => Err(Self::state_error(s)),
        }
    }

    /// Runs `f` on the unsealed state mutably.
    pub(crate) fn with_live_mut<R>(
        &self,
        f: impl FnOnce(&mut Live) -> R,
    ) -> Result<R, TijoriError> {
        let mut inner = self.inner();
        match &mut inner.state {
            State::Unsealed(l) => Ok(f(l)),
            s => Err(Self::state_error(s)),
        }
    }

    /// Enters quarantine: drops every key and alarms.
    pub(crate) fn quarantine(
        &self,
        reason: QuarantineReason,
        db_counter: u64,
        checkpoint_counter: u64,
    ) -> TijoriError {
        self.inner().state = State::Quarantined(reason);
        match reason {
            QuarantineReason::RollbackDetected => self.emit(VaultEvent::RollbackDetected {
                db_counter,
                checkpoint_counter,
            }),
            other => self.emit(VaultEvent::IntegrityAlarm {
                scope: None,
                handle: None,
                what: match other {
                    QuarantineReason::HeadMacInvalid => IntegrityWhat::HeadMac,
                    QuarantineReason::SlotSetChanged | QuarantineReason::UnknownSlot => {
                        IntegrityWhat::SlotSet
                    }
                    QuarantineReason::CheckpointMissing | QuarantineReason::CheckpointInvalid => {
                        IntegrityWhat::Checkpoint
                    }
                    _ => IntegrityWhat::VaultMac,
                },
            }),
        }
        TijoriError::Quarantined(reason)
    }

    /// Seals: drops MK, the sub-keys, host root and head cache. `Full` also clears the global scrub set's vault
    /// values. A no-op unless Unsealed.
    pub fn seal(&self, mode: SealMode) {
        {
            let mut inner = self.inner();
            if !matches!(inner.state, State::Unsealed(_)) {
                return;
            }
            inner.state = State::Sealed;
        }
        if mode == SealMode::Full {
            self.scrubber.clear_vault_values();
        }
        self.emit(VaultEvent::Sealed { mode });
    }

    /// Slots (works while sealed; unverified metadata).
    ///
    /// # Errors
    ///
    /// `Uninitialized`, `Store(_)`.
    pub async fn list_slots(&self) -> Result<Vec<SlotDescriptor>, TijoriError> {
        let vid = self.vault_id().ok_or(TijoriError::Uninitialized)?;
        if matches!(self.inner().state, State::Uninitialized) {
            return Err(TijoriError::Uninitialized);
        }
        Ok(self
            .deps
            .store
            .list_slots(vid)
            .await?
            .into_iter()
            .map(|s| SlotDescriptor {
                slot_id: s.slot_id,
                kind: s.kind,
                label: s.label,
                created_at_ms: s.created_at_ms,
            })
            .collect())
    }

    /// A host sub-key: `HKDF(host_root, "host/<label>")`. Stable across rekey unless the host root is rotated.
    ///
    /// # Errors
    ///
    /// `Sealed`, `Quarantined(_)`, `Uninitialized`.
    pub fn derive_subkey(&self, label: &HostKeyLabel) -> Result<Zeroizing<[u8; 32]>, TijoriError> {
        self.with_live(|l| derive_host(&l.keys.host_root, &l.vault.vault_id, label))
    }

    #[cfg(any(test, feature = "testkit"))]
    /// AEAD operations so far: (DEK unwraps, payload decryptions). Test instrumentation.
    pub fn aead_counts(&self) -> (u64, u64) {
        (
            self.stats.dek_unwraps.load(Ordering::Relaxed),
            self.stats.payload_decrypts.load(Ordering::Relaxed),
        )
    }

    pub(crate) fn count_unwrap(&self) {
        self.stats.dek_unwraps.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn count_decrypt(&self) {
        self.stats.payload_decrypts.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn derive_host(
    host_root: &[u8; 32],
    vault: &VaultId,
    label: &HostKeyLabel,
) -> Zeroizing<[u8; 32]> {
    crypto::derive(host_root, &vault.0, &format!("host/{}", label.as_str()))
}

#[cfg(test)]
mod tests;
