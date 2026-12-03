//! Key slots (spec 04 §4): the slot row, the inputs that open or create one, and the keychain seam.

use std::collections::BTreeMap;
use std::sync::Mutex;

use zeroize::Zeroizing;

use crate::error::KeychainErrorKind;
use crate::ids::SlotId;
use crate::kdf::Argon2Params;
use crate::secret::SecretString;

/// Slot kind code (bound into the slot AAD).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotKind {
    /// KEK = Argon2id(passphrase).
    Passphrase = 1,
    /// KEK = 32 random bytes in the OS keychain.
    Keychain = 2,
    /// age-encrypted MK (feature `age`, not built in this crate version).
    Age = 3,
}

impl SlotKind {
    /// From the stored code.
    pub fn from_code(c: u8) -> Option<SlotKind> {
        match c {
            1 => Some(SlotKind::Passphrase),
            2 => Some(SlotKind::Keychain),
            3 => Some(SlotKind::Age),
            _ => None,
        }
    }
}

/// One key slot row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeySlotRecord {
    /// Slot id.
    pub slot_id: SlotId,
    /// Kind.
    pub kind: SlotKind,
    /// Owner label (≤ 64 bytes).
    pub label: String,
    /// Kind params (canon Argon2 params for passphrase slots; empty for keychain slots).
    pub params: Vec<u8>,
    /// Nonce of the MK wrap (passphrase and keychain slots).
    pub wrap_nonce: Option<[u8; 24]>,
    /// `XChaCha20-Poly1305(KEK, wrap_nonce, MK, AAD_slot)` (48 bytes).
    pub wrapped_mk: Vec<u8>,
    /// Creation time.
    pub created_at_ms: i64,
}

/// What a slot list shows (works while sealed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotDescriptor {
    /// Slot id.
    pub slot_id: SlotId,
    /// Kind.
    pub kind: SlotKind,
    /// Label.
    pub label: String,
    /// Creation time.
    pub created_at_ms: i64,
}

/// A slot to create.
#[derive(Debug)]
pub enum NewSlot {
    /// Passphrase slot. `params` gives the Argon2 costs; tijori always draws a fresh 32-byte salt.
    Passphrase {
        /// Label.
        label: String,
        /// Passphrase (used as given, no normalisation).
        passphrase: SecretString,
        /// Costs; `None` = defaults (m 64 MiB, t 3, p 4).
        params: Option<Argon2Params>,
    },
    /// Keychain slot (needs `VaultDeps.keychain`).
    Keychain {
        /// Label.
        label: String,
    },
    /// age slot (feature `age`, not built in this crate version).
    Age {
        /// Label.
        label: String,
        /// `age1…` recipient.
        recipient: String,
    },
}

/// How to open the vault.
#[derive(Debug)]
pub enum UnsealInput {
    /// A passphrase; `slot = None` tries passphrase slots in creation order (at most 4).
    Passphrase {
        /// The slot, if known.
        slot: Option<SlotId>,
        /// The passphrase.
        passphrase: SecretString,
    },
    /// The keychain item of a keychain slot.
    Keychain {
        /// The slot, if known.
        slot: Option<SlotId>,
    },
    /// An age identity (feature `age`, not built in this crate version).
    Age {
        /// The slot, if known.
        slot: Option<SlotId>,
        /// Identity file contents.
        identity: SecretString,
    },
}

impl UnsealInput {
    pub(crate) fn kind(&self) -> SlotKind {
        match self {
            UnsealInput::Passphrase { .. } => SlotKind::Passphrase,
            UnsealInput::Keychain { .. } => SlotKind::Keychain,
            UnsealInput::Age { .. } => SlotKind::Age,
        }
    }

    pub(crate) fn slot(&self) -> Option<SlotId> {
        match self {
            UnsealInput::Passphrase { slot, .. }
            | UnsealInput::Keychain { slot }
            | UnsealInput::Age { slot, .. } => *slot,
        }
    }
}

/// Unseal options.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct UnsealOptions {
    /// Accept a detected rollback (or an invalid checkpoint) and re-baseline; passphrase or age slots only.
    pub accept_rollback: bool,
    /// Accept a missing checkpoint and re-baseline; passphrase or age slots only.
    pub accept_missing_checkpoint: bool,
}

/// The keychain item service name.
pub(crate) const KEYCHAIN_SERVICE: &str = "tijori";

/// OS keychain access (spec 04 §4.3). Implementations: [`MemKeychain`] here, and `OsKeychain` (crate `keyring`) in
/// the `system` modules of tijori-cli and daromadar-daemon. Async so an implementation can move blocking OS IPC off
/// the runtime.
#[async_trait::async_trait]
pub trait KeychainBackend: Send + Sync {
    /// Reads an item; `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// A [`KeychainErrorKind`] (no OS message text).
    async fn get(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainErrorKind>;
    /// Writes an item.
    ///
    /// # Errors
    ///
    /// A [`KeychainErrorKind`].
    async fn set(
        &self,
        service: &str,
        account: &str,
        value: &[u8],
    ) -> Result<(), KeychainErrorKind>;
    /// Deletes an item; an absent item is `Ok`.
    ///
    /// # Errors
    ///
    /// A [`KeychainErrorKind`].
    async fn delete(&self, service: &str, account: &str) -> Result<(), KeychainErrorKind>;
}

/// Keychain items by (service, account).
type Items = BTreeMap<(String, String), Zeroizing<Vec<u8>>>;

/// In-memory keychain (tests, single-process tools). An optional forced error simulates a locked keychain.
#[derive(Default)]
pub struct MemKeychain {
    items: Mutex<Items>,
    fail: Mutex<Option<KeychainErrorKind>>,
}

impl std::fmt::Debug for MemKeychain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.items.lock().map_or(0, |m| m.len());
        write!(f, "MemKeychain {{ items: {n} }}")
    }
}

impl MemKeychain {
    /// An empty keychain.
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes every later call fail with `kind` (`None` restores normal behaviour).
    pub fn set_failure(&self, kind: Option<KeychainErrorKind>) {
        *self
            .fail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kind;
    }

    fn check(&self) -> Result<(), KeychainErrorKind> {
        match *self
            .fail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            Some(k) => Err(k),
            None => Ok(()),
        }
    }

    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.items.lock().map_or(0, |m| m.len())
    }

    /// Whether no item is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait::async_trait]
impl KeychainBackend for MemKeychain {
    async fn get(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainErrorKind> {
        self.check()?;
        let m = self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(m.get(&(service.to_owned(), account.to_owned()))
            .map(|v| Zeroizing::new(v.to_vec())))
    }

    async fn set(
        &self,
        service: &str,
        account: &str,
        value: &[u8],
    ) -> Result<(), KeychainErrorKind> {
        self.check()?;
        let mut m = self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        m.insert(
            (service.to_owned(), account.to_owned()),
            Zeroizing::new(value.to_vec()),
        );
        Ok(())
    }

    async fn delete(&self, service: &str, account: &str) -> Result<(), KeychainErrorKind> {
        self.check()?;
        let mut m = self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        m.remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mem_keychain_roundtrip_and_failure() {
        let k = MemKeychain::new();
        assert!(k.is_empty());
        assert_eq!(k.get("s", "a").await.unwrap(), None);
        k.set("s", "a", b"v").await.unwrap();
        assert_eq!(k.get("s", "a").await.unwrap().unwrap().as_slice(), b"v");
        assert_eq!(k.len(), 1);
        assert!(format!("{k:?}").contains("items: 1"));
        k.set_failure(Some(KeychainErrorKind::Locked));
        assert_eq!(
            k.get("s", "a").await.unwrap_err(),
            KeychainErrorKind::Locked
        );
        assert_eq!(
            k.set("s", "a", b"x").await.unwrap_err(),
            KeychainErrorKind::Locked
        );
        assert_eq!(
            k.delete("s", "a").await.unwrap_err(),
            KeychainErrorKind::Locked
        );
        k.set_failure(None);
        k.delete("s", "a").await.unwrap();
        k.delete("s", "a").await.unwrap();
        assert!(k.is_empty());
    }

    #[test]
    fn slot_kind_codes() {
        for k in [SlotKind::Passphrase, SlotKind::Keychain, SlotKind::Age] {
            assert_eq!(SlotKind::from_code(k as u8), Some(k));
        }
        assert_eq!(SlotKind::from_code(0), None);
        let i = UnsealInput::Keychain { slot: None };
        assert_eq!(i.kind(), SlotKind::Keychain);
        assert_eq!(i.slot(), None);
        let s = SlotId(uuid::Uuid::from_bytes([1; 16]));
        let i = UnsealInput::Age {
            slot: Some(s),
            identity: "x".into(),
        };
        assert_eq!(i.kind(), SlotKind::Age);
        assert_eq!(i.slot(), Some(s));
    }
}
