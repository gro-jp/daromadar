//! Vault tests (spec 04 Tests). Fast tier: `KdfPolicy::TestOnly` with m = 8 KiB, `SeededEntropy`, `FixedClock`,
//! `MemVaultStore`.

mod aad;
#[cfg(feature = "age")]
mod age;
mod concurrency;
mod listing;
mod redteam;
mod rekey;
#[cfg(feature = "reveal")]
mod reveal;
mod rollback;
mod scrub;
mod slots;
mod slow;
mod state;
mod use_path;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use zeroize::Zeroizing;

use crate::error::{TijoriError, UseGateError};
use crate::events::VaultEvent;
use crate::ids::{Handle, ScopeId, VaultId};
use crate::inject::{InlineKdf, KdfRunner, UseGate, UseRecord};
use crate::kdf::{Argon2Params, KdfPolicy};
use crate::material::{SecretKind, SecretMaterial};
use crate::mem::{MemCheckpointStore, MemVaultStore};
use crate::pins::PinSpec;
use crate::secret::SecretString;
use crate::sinks::{HttpHeaderSink, HttpTarget};
use crate::slots::{KeychainBackend, MemKeychain, NewSlot, UnsealInput, UnsealOptions};
use crate::testkit::{FixedClock, RecordingObserver, SeededEntropy, SeqIdGen};

use super::{PutRequest, UseRequest, Vault, VaultConfig, VaultDeps, VaultState};

pub(crate) const T0: i64 = 1_767_225_600_000;
pub(crate) const PASS: &str = "correct horse battery";

/// Counts KDF runs.
#[derive(Default)]
pub(crate) struct CountingKdf(pub AtomicU64);

#[async_trait::async_trait]
impl KdfRunner for CountingKdf {
    async fn argon2id(
        &self,
        params: &Argon2Params,
        passphrase: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, TijoriError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        InlineKdf.argon2id(params, passphrase).await
    }
}

/// Records every use and can refuse.
#[derive(Default)]
pub(crate) struct ScriptGate {
    pub fail: AtomicBool,
    pub seen: Mutex<Vec<(u32, &'static str, String)>>,
}

#[async_trait::async_trait]
impl UseGate for ScriptGate {
    async fn before_use(&self, rec: &UseRecord<'_>) -> Result<(), UseGateError> {
        self.seen
            .lock()
            .unwrap()
            .push((rec.version, rec.sink, rec.target_origin.to_owned()));
        if self.fail.load(Ordering::SeqCst) {
            Err(UseGateError)
        } else {
            Ok(())
        }
    }
}

pub(crate) struct Fx {
    pub store: Arc<MemVaultStore>,
    pub ckpt: Arc<MemCheckpointStore>,
    pub clock: Arc<FixedClock>,
    pub obs: Arc<RecordingObserver>,
    pub keychain: Arc<MemKeychain>,
    pub kdf: Arc<CountingKdf>,
    pub gate: Arc<ScriptGate>,
    pub entropy: Arc<SeededEntropy>,
    pub with_keychain: bool,
}

pub(crate) fn test_params() -> Argon2Params {
    Argon2Params {
        m_kib: 8,
        t_cost: 1,
        p_cost: 1,
        salt: Vec::new(),
    }
}

pub(crate) fn pass_slot(pass: &str) -> NewSlot {
    NewSlot::Passphrase {
        label: "main".to_owned(),
        passphrase: pass.into(),
        params: Some(test_params()),
    }
}

pub(crate) fn pass_input(pass: &str) -> UnsealInput {
    UnsealInput::Passphrase {
        slot: None,
        passphrase: pass.into(),
    }
}

pub(crate) fn h(name: &str) -> Handle {
    Handle::parse(&format!("vault://test/{name}")).unwrap()
}

pub(crate) fn sc(n: u8) -> ScopeId {
    ScopeId(uuid::Uuid::from_bytes([n; 16]))
}

pub(crate) fn origin(url: &str) -> PinSpec {
    PinSpec::Origin {
        url: url.to_owned(),
        allow_subdomains: false,
        insecure_loopback: false,
    }
}

pub(crate) fn bearer(t: &str) -> SecretMaterial {
    SecretMaterial::BearerToken { token: t.into() }
}

pub(crate) fn http(name: &str, url: &str) -> UseRequest<HttpTarget> {
    UseRequest {
        scope: sc(1),
        handle: h(name),
        target: HttpTarget {
            url: url.to_owned(),
            method: "GET".to_owned(),
        },
        correlation: Some("call-1".to_owned()),
    }
}

impl Fx {
    pub(crate) fn new() -> Self {
        Fx {
            store: Arc::new(MemVaultStore::new()),
            ckpt: Arc::new(MemCheckpointStore::new()),
            clock: Arc::new(FixedClock::new(T0)),
            obs: Arc::new(RecordingObserver::new()),
            keychain: Arc::new(MemKeychain::new()),
            kdf: Arc::new(CountingKdf::default()),
            gate: Arc::new(ScriptGate::default()),
            entropy: Arc::new(SeededEntropy::new(7)),
            with_keychain: true,
        }
    }

    pub(crate) fn cfg() -> VaultConfig {
        VaultConfig {
            kdf_policy: KdfPolicy::TestOnly,
            ..VaultConfig::default()
        }
    }

    pub(crate) fn deps(&self) -> VaultDeps {
        VaultDeps {
            store: self.store.clone(),
            checkpoints: self.ckpt.clone(),
            clock: self.clock.clone(),
            entropy: self.entropy.clone(),
            ids: Arc::new(SeqIdGen::new(0x0190_f3c2_0000_0000)),
            kdf: self.kdf.clone(),
            keychain: self
                .with_keychain
                .then(|| self.keychain.clone() as Arc<dyn KeychainBackend>),
            observer: self.obs.clone(),
            use_gate: self.gate.clone(),
        }
    }

    pub(crate) async fn open_with(&self, cfg: VaultConfig) -> Vault {
        Vault::open(cfg, self.deps()).await.unwrap()
    }

    pub(crate) async fn open(&self) -> Vault {
        self.open_with(Self::cfg()).await
    }

    /// A new vault with one passphrase slot, unsealed.
    pub(crate) async fn init(&self) -> Vault {
        let v = self.open().await;
        v.init(pass_slot(PASS)).await.unwrap();
        v
    }

    /// A fresh handle on the same store, unsealed with the passphrase.
    pub(crate) async fn reopen(&self) -> Vault {
        let v = self.open().await;
        v.unseal(pass_input(PASS), UnsealOptions::default())
            .await
            .unwrap();
        v
    }

    pub(crate) fn vid(v: &Vault) -> VaultId {
        v.vault_id().unwrap()
    }

    pub(crate) fn events(&self) -> Vec<VaultEvent> {
        self.obs.events()
    }
}

pub(crate) async fn put_bearer(v: &Vault, name: &str, token: &str, pin: &str) -> u32 {
    v.put(PutRequest {
        scope: sc(1),
        handle: h(name),
        kind: SecretKind::BearerToken,
        material: bearer(token),
        pins: vec![origin(pin)],
        label: format!("label {name}"),
    })
    .await
    .unwrap()
}

/// The header value `use_secret(HttpHeaderSink)` delivers.
pub(crate) async fn header(v: &Vault, name: &str, url: &str) -> Result<String, TijoriError> {
    v.use_secret(
        HttpHeaderSink,
        http(name, url),
        async |d: crate::sinks::HeaderDelivery| d.value.expose().to_owned(),
    )
    .await
}

pub(crate) async fn unseal(v: &Vault, pass: &str) -> Result<super::UnsealReport, TijoriError> {
    v.unseal(pass_input(pass), UnsealOptions::default()).await
}

pub(crate) fn assert_state(v: &Vault, s: VaultState) {
    assert_eq!(v.state(), s);
}

pub(crate) fn secret(s: &str) -> SecretString {
    s.into()
}
