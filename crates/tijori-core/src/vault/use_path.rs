//! The use path (spec 04 §11.2), leak-scan matchers (§12.8), descriptors (§8.2) and the pin check (§10.2).

use std::sync::Arc;

use super::{Key, Keys, State, Vault};
use crate::error::{IntegrityWhat, LimitWhat, TijoriError};
use crate::events::{UseDenyReason, VaultEvent};
use crate::ids::{Handle, ScopeId, VaultId};
use crate::inject::UseRecord;
use crate::material::{SecretKind, SecretMaterial};
use crate::pins::match_origin;
use crate::records::{HeadRecord, VersionRecord};
use crate::scrub::LeakMatcher;
use crate::sinks::{DeliverCtx, Sink, token};

/// Re-runs of the use path after a concurrent commit explained a failure at step 4, 7 or 8.
const USE_RETRIES: u32 = 2;

/// One use of a secret.
#[derive(Clone, Debug)]
pub struct UseRequest<T> {
    /// Scope.
    pub scope: ScopeId,
    /// Handle.
    pub handle: Handle,
    /// What the host verified and is about to act on.
    pub target: T,
    /// Opaque host string (≤ 128 bytes), e.g. a call id.
    pub correlation: Option<String>,
}

/// What a model may see about a secret (spec 04 §8.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandleDescriptor {
    /// Scope.
    pub scope: ScopeId,
    /// Handle.
    pub handle: Handle,
    /// Kind (header name included).
    pub kind: SecretKind,
    /// Canonical pins.
    pub pins: Vec<String>,
    /// Label.
    pub label: String,
    /// Current version.
    pub current_version: u32,
    /// BasicAuth or WebLogin.
    pub has_username: bool,
    /// WebLogin with a TOTP configuration.
    pub has_totp: bool,
    /// Creation time of the current version.
    pub created_at_ms: i64,
    /// True only when unsealed and the current version's wrapped DEK opened under the expected AAD.
    pub verified: bool,
}

/// Metadata of one version (unverified display data).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionMeta {
    /// Version.
    pub version: u32,
    /// Kind name.
    pub kind: &'static str,
    /// Canonical pins.
    pub pins: Vec<String>,
    /// Label.
    pub label: String,
    /// Creation time.
    pub created_at_ms: i64,
    /// Destruction time of its DEK.
    pub destroyed_at_ms: Option<i64>,
}

/// A pin decision for display and policy input (spec 04 §10.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinCheck {
    /// Whether an origin pin matches.
    pub matched: bool,
    /// `scheme://host:port` of the target (`""` when it did not parse).
    pub target_origin: String,
    /// As `HandleDescriptor::verified`.
    pub verified: bool,
}

fn deny_reason(e: &TijoriError) -> Option<UseDenyReason> {
    Some(match e {
        TijoriError::Sealed => UseDenyReason::Sealed,
        TijoriError::Quarantined(_) => UseDenyReason::Quarantined,
        TijoriError::NotFound => UseDenyReason::NotFound,
        TijoriError::Tombstoned => UseDenyReason::Tombstoned,
        TijoriError::KindMismatch { .. } | TijoriError::NoTotp => UseDenyReason::KindMismatch,
        TijoriError::TargetRejected { .. } => UseDenyReason::TargetRejected,
        TijoriError::PinViolation { .. } => UseDenyReason::PinViolation,
        TijoriError::FieldRejected { .. } => UseDenyReason::FieldRejected,
        TijoriError::Integrity(_) => UseDenyReason::Integrity,
        TijoriError::AuditUnavailable => UseDenyReason::AuditUnavailable,
        _ => return None,
    })
}

/// The loaded and opened state of one use, before the gate.
struct Opened {
    head: HeadRecord,
    row: VersionRecord,
    material: SecretMaterial,
}

/// Who is using a secret, for events.
struct UseCtx<'a> {
    scope: ScopeId,
    handle: &'a Handle,
    sink: &'static str,
    origin: &'a str,
    correlation: Option<&'a str>,
}

impl Vault {
    fn denied(&self, u: &UseCtx<'_>, e: TijoriError) -> TijoriError {
        let e = match e {
            TijoriError::PinViolation { target_origin, .. } => TijoriError::PinViolation {
                handle: Some(u.handle.clone()),
                sink: Some(u.sink),
                target_origin,
            },
            e => e,
        };
        if let Some(reason) = deny_reason(&e) {
            self.emit(VaultEvent::UseDenied {
                scope: u.scope,
                handle: u.handle.clone(),
                sink: u.sink,
                reason,
                target_origin: u.origin.to_owned(),
                correlation: u.correlation.map(str::to_owned),
            });
        }
        e
    }

    pub(super) fn integrity(
        &self,
        scope: ScopeId,
        handle: &Handle,
        what: IntegrityWhat,
        mark: bool,
    ) -> TijoriError {
        if mark {
            let _ = self.with_live_mut(|l| {
                l.corrupt.insert((scope, handle.clone()));
                l.meta.remove(&(scope, handle.clone()));
            });
        }
        self.emit(VaultEvent::IntegrityAlarm {
            scope: Some(scope),
            handle: Some(handle.clone()),
            what,
        });
        TijoriError::Integrity(what)
    }

    /// Whether the cached state or the store moved since a use read `keys` and `counter` at step 3: a commit of
    /// this process (a rekey replaces the keys) or of another one.
    async fn moved_since(
        &self,
        keys: &Arc<Keys>,
        vid: VaultId,
        counter: u64,
    ) -> Result<bool, TijoriError> {
        let same = self
            .with_live(|l| Arc::ptr_eq(&l.keys, keys) && l.vault.counter == counter)
            .unwrap_or(false);
        Ok(!same || self.deps.store.counter(vid).await? != Some(counter))
    }

    /// §11.2 steps 1–8 (steps 5 and 6 through `check`, which never touches ciphertext). A failure at step 4, 7 or
    /// 8 that a concurrent commit explains (the version was destroyed, or a rekey re-wrapped its DEK) runs the
    /// steps again from step 1, at most `USE_RETRIES` times; only a failure on unchanged state is an integrity
    /// alarm.
    async fn open_for_use(
        &self,
        u: &UseCtx<'_>,
        check: impl Fn(&VersionRecord) -> Result<(), TijoriError>,
    ) -> Result<Opened, TijoriError> {
        let key: Key = (u.scope, u.handle.clone());
        let mut retries = 0;
        loop {
            // 1. state
            self.with_live(|_| ()).map_err(|e| self.denied(u, e))?;
            // 2. store counter vs cached
            self.sync().await.map_err(|e| self.denied(u, e))?;
            // 3. head
            let (keys, vid, head, corrupt, counter) = self
                .with_live(|l| {
                    (
                        l.keys.clone(),
                        l.vault.vault_id,
                        l.heads.get(&key).cloned(),
                        l.corrupt.contains(&key),
                        l.vault.counter,
                    )
                })
                .map_err(|e| self.denied(u, e))?;
            let head = head
                .ok_or(TijoriError::NotFound)
                .map_err(|e| self.denied(u, e))?;
            if head.tombstoned {
                return Err(self.denied(u, TijoriError::Tombstoned));
            }
            if corrupt {
                return Err(self.denied(u, TijoriError::Integrity(IntegrityWhat::DekWrap)));
            }
            // 4. version row
            let row = self
                .deps
                .store
                .get_version(vid, u.scope, u.handle, head.current_version)
                .await?;
            if let Err(what) = Self::check_row(&head, row.as_ref()) {
                // A writer that committed since step 2 destroyed it: run the steps again.
                if retries < USE_RETRIES && self.moved_since(&keys, vid, counter).await? {
                    retries += 1;
                    continue;
                }
                let e = self.integrity(u.scope, u.handle, what, false);
                return Err(self.denied(u, e));
            }
            let Some(row) = row else {
                return Err(self.denied(u, TijoriError::Integrity(IntegrityWhat::VersionRow)));
            };
            // 5, 6. kind × sink, target and pins (row pins; no ciphertext touched)
            check(&row).map_err(|e| self.denied(u, e))?;
            // 7. unwrap the DEK under the AAD of the requested identity; 8. decrypt and decode the payload
            let opened = self
                .unwrap_dek(&keys, &vid, &u.scope, u.handle, head.current_version, &row)
                .and_then(|dek| {
                    Self::check_kind(&head, &row)?;
                    self.decrypt_payload(&dek, &vid, &u.scope, u.handle, head.current_version, &row)
                });
            let material = match opened {
                Ok(m) => m,
                Err(what) => {
                    // A rekey that committed since step 3 re-wrapped the DEK under a new key: run the steps again.
                    if retries < USE_RETRIES && self.moved_since(&keys, vid, counter).await? {
                        retries += 1;
                        continue;
                    }
                    let e = self.integrity(u.scope, u.handle, what, true);
                    return Err(self.denied(u, e));
                }
            };
            return Ok(Opened {
                head,
                row,
                material,
            });
        }
    }

    /// Uses a secret (spec 04 §11.2): checks state, head, kind and pins BEFORE unwrapping; then unwraps and
    /// decrypts, awaits the host's `UseGate` with the version it loaded, builds the delivery, emits `SecretUsed`
    /// and awaits `f(delivery)`; the delivery is zeroized when `f` returns. No lock is held while the gate or `f`
    /// runs.
    ///
    /// # Errors
    ///
    /// `Sealed`, `Quarantined`, `Uninitialized`, `NotFound`, `Tombstoned`, `KindMismatch`, `NoTotp`,
    /// `TargetRejected`, `PinViolation`, `FieldRejected`, `Integrity(_)`, `AuditUnavailable`,
    /// `AccessTokenExpired`, `Limits(Correlation)`, `Store(_)`.
    pub async fn use_secret<S, F, R>(
        &self,
        _sink: S,
        req: UseRequest<S::Target>,
        f: F,
    ) -> Result<R, TijoriError>
    where
        S: Sink,
        F: AsyncFnOnce(S::Delivered) -> R,
    {
        if req.correlation.as_ref().is_some_and(|c| c.len() > 128) {
            return Err(TijoriError::Limits(LimitWhat::Correlation));
        }
        let origin = S::target_origin(&req.target);
        let u = UseCtx {
            scope: req.scope,
            handle: &req.handle,
            sink: S::NAME,
            origin: &origin,
            correlation: req.correlation.as_deref(),
        };
        let target = &req.target;
        let opened = self
            .open_for_use(&u, |row| {
                S::check_kind(row.kind, &row.kind_param, token())?;
                S::check_target(target, &row.pins, token())
            })
            .await?;
        let version = opened.head.current_version;
        let ctx = DeliverCtx {
            material: &opened.material,
            kind_param: &opened.row.kind_param,
            version,
            now_ms: self.now(),
        };
        S::check_material(&ctx, token()).map_err(|e| self.denied(&u, e))?;
        // 9. the host's durability gate
        let rec = UseRecord {
            scope: &req.scope,
            handle: &req.handle,
            version,
            sink: S::NAME,
            target_origin: &origin,
            correlation: req.correlation.as_deref(),
        };
        if self.deps.use_gate.before_use(&rec).await.is_err() {
            drop(opened);
            return Err(self.denied(&u, TijoriError::AuditUnavailable));
        }
        // 10. delivery, event, closure (the delivery uses the time checked above). Every check that could make
        // `deliver` fail ran in `check_material` before the gate; an error here is a bug, still reported as denied.
        let delivery = S::deliver(target, &ctx, token()).map_err(|e| self.denied(&u, e))?;
        drop(opened);
        self.emit(VaultEvent::SecretUsed {
            scope: req.scope,
            handle: req.handle.clone(),
            version,
            sink: S::NAME,
            target_origin: origin.clone(),
            correlation: req.correlation.clone(),
        });
        Ok(f(delivery).await)
    }

    /// A leak-scan matcher over every scrub value of the CURRENT version (spec 04 §12.8): use-path steps 1–4, 7, 8
    /// and the gate (sink `"leak_scan"`, origin `""`); no pin check, nothing leaves the process.
    ///
    /// # Errors
    ///
    /// As [`Vault::use_secret`] without the kind and pin errors.
    pub async fn leak_matcher(
        &self,
        scope: ScopeId,
        handle: &Handle,
    ) -> Result<LeakMatcher, TijoriError> {
        let u = UseCtx {
            scope,
            handle,
            sink: "leak_scan",
            origin: "",
            correlation: None,
        };
        let opened = self.open_for_use(&u, |_| Ok(())).await?;
        let rec = UseRecord {
            scope: &scope,
            handle,
            version: opened.head.current_version,
            sink: "leak_scan",
            target_origin: "",
            correlation: None,
        };
        if self.deps.use_gate.before_use(&rec).await.is_err() {
            drop(opened);
            return Err(self.denied(&u, TijoriError::AuditUnavailable));
        }
        let values = opened.material.scrub_values();
        let m = LeakMatcher::from_values(&values.iter().map(|v| v.as_slice()).collect::<Vec<_>>());
        self.emit(VaultEvent::SecretUsed {
            scope,
            handle: handle.clone(),
            version: opened.head.current_version,
            sink: "leak_scan",
            target_origin: String::new(),
            correlation: None,
        });
        Ok(m)
    }

    /// The plaintext of the current version of (scope, handle) for the owner (feature `reveal`, spec 04 §11.1;
    /// only the standalone `tijori` CLI enables it, never a daromadar crate). Requires Unsealed and a fresh proof:
    /// `passphrase` must open a passphrase slot of this vault to the MK in memory, whatever slot opened the vault;
    /// a wrong passphrase counts towards the unseal throttle. Then the use path steps 1–4, 7 and 8 and the
    /// `UseGate` run as for a sink, with the sink name `"reveal"` in the gate record and in `SecretUsed` /
    /// `UseDenied`.
    ///
    /// # Errors
    ///
    /// State errors; `UnsealThrottled`; `BadCredential`; `NotFound`, `Tombstoned`, `Integrity(_)`,
    /// `AuditUnavailable`; `Store(_)`.
    #[cfg(feature = "reveal")]
    pub async fn reveal(
        &self,
        scope: ScopeId,
        handle: &Handle,
        passphrase: crate::secret::SecretString,
    ) -> Result<SecretMaterial, TijoriError> {
        use crate::slots::{SlotKind, UnsealInput};
        let (vid, keys, mut slots) =
            self.with_live(|l| (l.vault.vault_id, l.keys.clone(), l.slots.clone()))?;
        self.throttle()?;
        slots.retain(|s| s.kind == SlotKind::Passphrase);
        slots.sort_by_key(|s| (s.created_at_ms, s.slot_id));
        let input = UnsealInput::Passphrase {
            slot: None,
            passphrase,
        };
        let mut proven = false;
        for s in slots.iter().take(4) {
            if let Ok(mk) = self.open_slot(&vid, s, &input).await
                && *mk == *keys.mk
            {
                proven = true;
                break;
            }
        }
        drop(keys);
        if !proven {
            self.record_failure();
            return Err(TijoriError::BadCredential);
        }
        self.inner().failures = 0;
        let u = UseCtx {
            scope,
            handle,
            sink: "reveal",
            origin: "",
            correlation: None,
        };
        let opened = self.open_for_use(&u, |_| Ok(())).await?;
        let rec = UseRecord {
            scope: &scope,
            handle,
            version: opened.head.current_version,
            sink: "reveal",
            target_origin: "",
            correlation: None,
        };
        if self.deps.use_gate.before_use(&rec).await.is_err() {
            drop(opened);
            return Err(self.denied(&u, TijoriError::AuditUnavailable));
        }
        self.emit(VaultEvent::SecretUsed {
            scope,
            handle: handle.clone(),
            version: opened.head.current_version,
            sink: "reveal",
            target_origin: String::new(),
            correlation: None,
        });
        Ok(opened.material)
    }

    fn descriptor(
        head: &HeadRecord,
        row: &VersionRecord,
        verified: bool,
    ) -> Option<HandleDescriptor> {
        let kind = SecretKind::from_code(row.kind, &row.kind_param)?;
        Some(HandleDescriptor {
            scope: head.scope,
            handle: head.handle.clone(),
            has_username: matches!(kind, SecretKind::BasicAuth | SecretKind::WebLogin),
            has_totp: matches!(kind, SecretKind::WebLogin) && row.kind_param == "totp",
            kind,
            pins: row.pins.clone(),
            label: row.label.clone(),
            current_version: head.current_version,
            created_at_ms: row.created_at_ms,
            verified,
        })
    }

    /// Heads to describe: from the verified cache when unsealed, from the store otherwise.
    async fn heads_for_display(
        &self,
    ) -> Result<(crate::ids::VaultId, Vec<HeadRecord>, bool), TijoriError> {
        let unsealed = {
            let inner = self.inner();
            match &inner.state {
                State::Uninitialized => return Err(TijoriError::Uninitialized),
                State::Unsealed(_) => true,
                _ => false,
            }
        };
        let vid = self.vault_id().ok_or(TijoriError::Uninitialized)?;
        // A sync that fails (the vault quarantined itself, or the store failed) falls back to the unverified store
        // rows: §8.2 lists Quarantined as `Ok` with `verified = false`.
        if unsealed
            && self.sync().await.is_ok()
            && let Ok(heads) = self.with_live(|l| l.heads.values().cloned().collect())
        {
            return Ok((vid, heads, true));
        }
        Ok((vid, self.deps.store.list_heads(vid).await?, false))
    }

    /// Verified when unsealed, the handle is not corrupt and the wrapped DEK opens under the expected AAD.
    fn verify_row(&self, head: &HeadRecord, row: &VersionRecord) -> bool {
        let key = (head.scope, head.handle.clone());
        let Ok(Some((keys, vid))) = self
            .with_live(|l| (!l.corrupt.contains(&key)).then(|| (l.keys.clone(), l.vault.vault_id)))
        else {
            return false;
        };
        Self::check_row(head, Some(row)).is_ok()
            && self
                .unwrap_dek(
                    &keys,
                    &vid,
                    &head.scope,
                    &head.handle,
                    head.current_version,
                    row,
                )
                .is_ok()
    }

    async fn describe_head(
        &self,
        vid: crate::ids::VaultId,
        head: &HeadRecord,
        unsealed: bool,
    ) -> Result<Option<HandleDescriptor>, TijoriError> {
        let Some(row) = self
            .deps
            .store
            .get_version(vid, head.scope, &head.handle, head.current_version)
            .await?
        else {
            return Ok(None);
        };
        let verified = unsealed && self.verify_row(head, &row);
        Ok(Self::descriptor(head, &row, verified))
    }

    /// Live handles (all scopes, or one). Works while Sealed or Quarantined with `verified = false`.
    ///
    /// # Errors
    ///
    /// `Uninitialized`, `Store(_)`.
    pub async fn list(&self, scope: Option<ScopeId>) -> Result<Vec<HandleDescriptor>, TijoriError> {
        let (vid, heads, unsealed) = self.heads_for_display().await?;
        let mut out = Vec::new();
        for h in heads
            .iter()
            .filter(|h| !h.tombstoned && scope.is_none_or(|s| s == h.scope))
        {
            if let Some(d) = self.describe_head(vid, h, unsealed).await? {
                out.push(d);
            }
        }
        Ok(out)
    }

    /// One handle's descriptor.
    ///
    /// # Errors
    ///
    /// `Uninitialized`, `NotFound`, `Tombstoned`, `Integrity(VersionRow)` (no displayable current row),
    /// `Store(_)`.
    pub async fn describe(
        &self,
        scope: ScopeId,
        handle: &Handle,
    ) -> Result<HandleDescriptor, TijoriError> {
        let (vid, heads, unsealed) = self.heads_for_display().await?;
        let h = heads
            .iter()
            .find(|h| h.scope == scope && h.handle == *handle)
            .ok_or(TijoriError::NotFound)?;
        if h.tombstoned {
            return Err(TijoriError::Tombstoned);
        }
        self.describe_head(vid, h, unsealed)
            .await?
            .ok_or(TijoriError::Integrity(IntegrityWhat::VersionRow))
    }

    /// Every version's metadata (unverified display data), ascending.
    ///
    /// # Errors
    ///
    /// `Uninitialized`, `Store(_)`.
    pub async fn history(
        &self,
        scope: ScopeId,
        handle: &Handle,
    ) -> Result<Vec<VersionMeta>, TijoriError> {
        let (vid, _, _) = self.heads_for_display().await?;
        Ok(self
            .deps
            .store
            .list_versions(vid, scope, handle)
            .await?
            .into_iter()
            .map(|r| VersionMeta {
                version: r.version,
                kind: crate::material::kind_name(r.kind),
                pins: r.pins,
                label: r.label,
                created_at_ms: r.created_at_ms,
                destroyed_at_ms: r.destroyed_at_ms,
            })
            .collect())
    }

    /// The pins of the current version of (scope, handle) against `target`, with the matcher `use_secret`
    /// applies. Works in every state except Uninitialized and performs no AEAD operation; `verified` is true
    /// only when unsealed and the row equals the metadata verified at the last unseal or refresh.
    ///
    /// # Errors
    ///
    /// `Uninitialized`, `NotFound`, `Tombstoned`, `Integrity(VersionRow)`, `Store(_)`.
    pub async fn pin_check(
        &self,
        scope: ScopeId,
        handle: &Handle,
        target: &str,
    ) -> Result<PinCheck, TijoriError> {
        let (vid, heads, unsealed) = self.heads_for_display().await?;
        let h = heads
            .iter()
            .find(|h| h.scope == scope && h.handle == *handle)
            .ok_or(TijoriError::NotFound)?;
        if h.tombstoned {
            return Err(TijoriError::Tombstoned);
        }
        let row = self
            .deps
            .store
            .get_version(vid, scope, handle, h.current_version)
            .await?
            .ok_or(TijoriError::Integrity(IntegrityWhat::VersionRow))?;
        let verified = unsealed
            && self
                .with_live(|l| {
                    let key = (scope, handle.clone());
                    !l.corrupt.contains(&key)
                        && l.meta
                            .get(&key)
                            .is_some_and(|m| *m == super::load::meta_of(&row))
                })
                .unwrap_or(false);
        let (matched, target_origin) = match match_origin(&row.pins, target) {
            Ok(_) => (
                true,
                crate::pins::parse_target(target)
                    .map(|t| t.origin)
                    .unwrap_or_default(),
            ),
            Err(TijoriError::PinViolation { target_origin, .. })
            | Err(TijoriError::TargetRejected { target_origin, .. }) => (false, target_origin),
            Err(_) => (false, String::new()),
        };
        Ok(PinCheck {
            matched,
            target_origin,
            verified,
        })
    }
}
