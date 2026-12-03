//! Mutations (spec 04 §9.3): every one is a single commit, CAS on the vault counter, under the writer lock. After
//! a commit the state is reloaded and re-verified, the scrubber rebuilt and the checkpoint written.

use std::sync::Arc;

use zeroize::Zeroizing;

use super::load::LoadFail;
use super::{Key, Keys, Live, State, Vault};
use crate::error::{IntegrityWhat, LimitWhat, StoreError, TijoriError};
use crate::events::{CommitOp, VaultEvent};
use crate::ids::{Handle, ScopeId, SlotId};
use crate::material::{SecretKind, SecretMaterial};
use crate::pins::{PinSpec, canonical_pins};
use crate::records::{HeadRecord, VaultRecord, VersionRecord};
use crate::secret::SecretString;
use crate::slots::{KeySlotRecord, NewSlot, SlotKind};
use crate::store::{CommitBatch, RewrapVersion};

/// Largest label (spec 04 §20).
pub(crate) const MAX_LABEL: usize = 200;

/// A new secret.
#[derive(Debug)]
pub struct PutRequest {
    /// Scope.
    pub scope: ScopeId,
    /// Handle.
    pub handle: Handle,
    /// Kind (header name included).
    pub kind: SecretKind,
    /// Plaintext.
    pub material: SecretMaterial,
    /// At least one pin.
    pub pins: Vec<PinSpec>,
    /// Label (≤ 200 bytes).
    pub label: String,
}

/// The result of an OAuth2 refresh.
#[derive(Debug)]
pub struct OAuth2Update {
    /// New access token.
    pub access_token: SecretString,
    /// Its expiry.
    pub access_expires_at_ms: Option<i64>,
    /// New refresh token; `None` keeps the old one.
    pub refresh_token: Option<SecretString>,
}

/// What a commit changes.
#[derive(Default)]
pub(crate) struct Plan {
    pub op: Option<CommitOp>,
    pub heads: Vec<HeadRecord>,
    pub insert: Vec<VersionRecord>,
    pub destroy: Vec<(ScopeId, Handle, u32)>,
    pub rewrap: Vec<RewrapVersion>,
    pub upsert_slots: Vec<KeySlotRecord>,
    pub delete_slots: Vec<SlotId>,
    pub scope: Option<ScopeId>,
    pub handle: Option<Handle>,
    pub version: Option<u32>,
    pub previous: Option<u32>,
    pub rekey: Option<RekeyPart>,
    /// The scrub values the commit gives each handle it changes (`None`: the handle has none left), applied
    /// directly when the reload after the commit fails.
    pub scrub: Vec<(Key, Option<ScrubList>)>,
}

/// The scrub values of one handle.
pub(crate) type ScrubList = Vec<Zeroizing<Vec<u8>>>;

/// Vault row changes of a rekey.
pub(crate) struct RekeyPart {
    pub keys: Arc<Keys>,
    pub host_root_nonce: [u8; 24],
    pub host_root_ct: Vec<u8>,
}

/// How a replace gets its new material.
pub(crate) enum Source<'a> {
    New(&'a SecretMaterial),
    OAuth(&'a OAuth2Update),
}

/// One mutation, re-planned on every attempt.
pub(crate) enum Op<'a> {
    Put {
        req: &'a PutRequest,
        pins: &'a [String],
    },
    Replace {
        op: CommitOp,
        scope: ScopeId,
        handle: &'a Handle,
        expected: Option<u32>,
        source: Source<'a>,
    },
    Repin {
        scope: ScopeId,
        handle: &'a Handle,
        pins: &'a [String],
        label: Option<&'a str>,
        expected: Option<u32>,
    },
    Delete {
        scope: ScopeId,
        handle: &'a Handle,
        expected: Option<u32>,
    },
    Slots {
        op: CommitOp,
        add: Option<&'a KeySlotRecord>,
        remove: Option<SlotId>,
    },
}

/// A commit outcome.
pub(crate) enum CommitErr {
    /// Another writer moved the counter: refresh and plan again.
    Retry,
    /// Final.
    Fail(TijoriError),
}

impl From<TijoriError> for CommitErr {
    fn from(e: TijoriError) -> Self {
        CommitErr::Fail(e)
    }
}

/// A snapshot of what planning needs from the live state.
pub(crate) struct Snap {
    pub keys: Arc<Keys>,
    pub vault: VaultRecord,
    pub head: Option<HeadRecord>,
    pub corrupt: bool,
    pub meta: Option<super::Meta>,
    pub slots: Vec<KeySlotRecord>,
}

fn live_head(snap: &Snap, expected: Option<u32>) -> Result<HeadRecord, TijoriError> {
    let h = snap.head.clone().ok_or(TijoriError::NotFound)?;
    if h.tombstoned {
        return Err(TijoriError::Tombstoned);
    }
    if let Some(e) = expected
        && e != h.current_version
    {
        return Err(TijoriError::VersionConflict {
            current: h.current_version,
        });
    }
    Ok(h)
}

/// The verified metadata of the head's current version; a corrupt handle cannot be replaced (delete it).
fn verified_meta(snap: &Snap, head: &HeadRecord) -> Result<super::Meta, TijoriError> {
    match (&snap.meta, snap.corrupt) {
        (Some(m), false) if m.version == head.current_version => Ok(m.clone()),
        _ => Err(TijoriError::Integrity(IntegrityWhat::DekWrap)),
    }
}

pub(super) fn new_head(scope: ScopeId, handle: &Handle, version: u32, kind: u8) -> HeadRecord {
    HeadRecord {
        scope,
        handle: handle.clone(),
        current_version: version,
        min_version: version,
        tombstoned: false,
        kind_code: kind,
        updated_counter: 0,
        updated_at_ms: 0,
        mac: [0; 32],
    }
}

impl Vault {
    fn snap(&self, key: Option<(ScopeId, &Handle)>) -> Result<Snap, TijoriError> {
        self.with_live(|l| {
            let k = key.map(|(s, h)| (s, h.clone()));
            Snap {
                keys: l.keys.clone(),
                vault: l.vault.clone(),
                head: k.as_ref().and_then(|k| l.heads.get(k).cloned()),
                corrupt: k.as_ref().is_some_and(|k| l.corrupt.contains(k)),
                meta: k.as_ref().and_then(|k| l.meta.get(k).cloned()),
                slots: l.slots.clone(),
            }
        })
    }

    /// Opens the current material of a live head from its stored row.
    async fn current_material(
        &self,
        snap: &Snap,
        head: &HeadRecord,
    ) -> Result<SecretMaterial, TijoriError> {
        let vid = snap.vault.vault_id;
        let row = self
            .deps
            .store
            .get_version(vid, head.scope, &head.handle, head.current_version)
            .await?;
        self.open_version(&snap.keys, &vid, head, row.as_ref())
            .map_err(TijoriError::Integrity)
    }

    async fn plan(&self, op: &Op<'_>) -> Result<Plan, TijoriError> {
        match op {
            Op::Put { req, pins } => {
                let snap = self.snap(Some((req.scope, &req.handle)))?;
                let version = match &snap.head {
                    Some(h) if !h.tombstoned => return Err(TijoriError::AlreadyExists),
                    Some(h) => h.min_version,
                    None => 1,
                };
                if self
                    .scrubber
                    .would_exceed(Some((req.scope, &req.handle)), &req.material.scrub_values())
                {
                    return Err(TijoriError::Limits(LimitWhat::ScrubPatterns));
                }
                let kind = req.kind.code();
                let row = self.seal_version(
                    &snap.keys,
                    &snap.vault.vault_id,
                    req.scope,
                    &req.handle,
                    version,
                    (
                        kind,
                        req.material.kind_param(&req.kind),
                        pins.to_vec(),
                        req.label.clone(),
                    ),
                    &req.material,
                    snap.vault.counter + 1,
                )?;
                Ok(Plan {
                    op: Some(CommitOp::Put),
                    heads: vec![new_head(req.scope, &req.handle, version, kind)],
                    insert: vec![row],
                    scope: Some(req.scope),
                    handle: Some(req.handle.clone()),
                    version: Some(version),
                    scrub: vec![(
                        (req.scope, req.handle.clone()),
                        Some(req.material.scrub_values()),
                    )],
                    ..Plan::default()
                })
            }
            Op::Replace {
                op,
                scope,
                handle,
                expected,
                source,
            } => {
                let snap = self.snap(Some((*scope, handle)))?;
                let head = live_head(&snap, *expected)?;
                let meta = verified_meta(&snap, &head)?;
                let kind = SecretKind::from_code(meta.kind, &meta.kind_param)
                    .ok_or(TijoriError::Integrity(IntegrityWhat::Payload))?;
                let owned;
                let material: &SecretMaterial = match source {
                    Source::New(m) => m,
                    Source::OAuth(u) => {
                        let SecretMaterial::OAuth2Refresh {
                            client_id,
                            client_secret,
                            refresh_token,
                            ..
                        } = self.current_material(&snap, &head).await?
                        else {
                            return Err(TijoriError::KindMismatch {
                                kind: kind.name(),
                                sink: "oauth2_refresh",
                            });
                        };
                        owned = SecretMaterial::OAuth2Refresh {
                            client_id,
                            client_secret,
                            refresh_token: match &u.refresh_token {
                                Some(r) => r.duplicate(),
                                None => refresh_token,
                            },
                            access_token: Some(u.access_token.duplicate()),
                            access_expires_at_ms: u.access_expires_at_ms,
                        };
                        &owned
                    }
                };
                material.validate(&kind)?;
                if self
                    .scrubber
                    .would_exceed(Some((*scope, handle)), &material.scrub_values())
                {
                    return Err(TijoriError::Limits(LimitWhat::ScrubPatterns));
                }
                let v = head.current_version;
                let row = self.seal_version(
                    &snap.keys,
                    &snap.vault.vault_id,
                    *scope,
                    handle,
                    v + 1,
                    (
                        meta.kind,
                        material.kind_param(&kind),
                        meta.pins.clone(),
                        meta.label.clone(),
                    ),
                    material,
                    snap.vault.counter + 1,
                )?;
                Ok(Plan {
                    op: Some(*op),
                    heads: vec![new_head(*scope, handle, v + 1, meta.kind)],
                    insert: vec![row],
                    destroy: vec![(*scope, (*handle).clone(), v)],
                    scope: Some(*scope),
                    handle: Some((*handle).clone()),
                    version: Some(v + 1),
                    previous: Some(v),
                    scrub: vec![((*scope, (*handle).clone()), Some(material.scrub_values()))],
                    ..Plan::default()
                })
            }
            Op::Repin {
                scope,
                handle,
                pins,
                label,
                expected,
            } => {
                let snap = self.snap(Some((*scope, handle)))?;
                let head = live_head(&snap, *expected)?;
                let meta = verified_meta(&snap, &head)?;
                let material = self.current_material(&snap, &head).await?;
                let v = head.current_version;
                let label = label.map_or_else(|| meta.label.clone(), str::to_owned);
                let new_row = self.seal_version(
                    &snap.keys,
                    &snap.vault.vault_id,
                    *scope,
                    handle,
                    v + 1,
                    (meta.kind, meta.kind_param.clone(), pins.to_vec(), label),
                    &material,
                    snap.vault.counter + 1,
                )?;
                Ok(Plan {
                    op: Some(CommitOp::Repin),
                    heads: vec![new_head(*scope, handle, v + 1, meta.kind)],
                    insert: vec![new_row],
                    destroy: vec![(*scope, (*handle).clone(), v)],
                    scope: Some(*scope),
                    handle: Some((*handle).clone()),
                    version: Some(v + 1),
                    previous: Some(v),
                    scrub: vec![((*scope, (*handle).clone()), Some(material.scrub_values()))],
                    ..Plan::default()
                })
            }
            Op::Delete {
                scope,
                handle,
                expected,
            } => {
                let snap = self.snap(Some((*scope, handle)))?;
                let head = live_head(&snap, *expected)?;
                let destroy = self
                    .deps
                    .store
                    .list_versions(snap.vault.vault_id, *scope, handle)
                    .await?
                    .into_iter()
                    .filter(|r| r.sealed.is_some())
                    .map(|r| (r.scope, r.handle, r.version))
                    .collect();
                let mut h = head.clone();
                h.tombstoned = true;
                h.min_version = head.current_version + 1;
                Ok(Plan {
                    op: Some(CommitOp::Delete),
                    heads: vec![h],
                    destroy,
                    scope: Some(*scope),
                    handle: Some((*handle).clone()),
                    previous: Some(head.current_version),
                    scrub: vec![((*scope, (*handle).clone()), None)],
                    ..Plan::default()
                })
            }
            Op::Slots { op, add, remove } => {
                let snap = self.snap(None)?;
                let mut count = snap.slots.len();
                if let Some(id) = remove {
                    if !snap.slots.iter().any(|s| s.slot_id == *id) {
                        return Err(TijoriError::NotFound);
                    }
                    count -= 1;
                }
                if add.is_some() {
                    count += 1;
                }
                if count == 0 || count > super::unseal::MAX_SLOTS {
                    return Err(TijoriError::Limits(LimitWhat::Slots));
                }
                Ok(Plan {
                    op: Some(*op),
                    upsert_slots: add.map(|s| vec![s.clone()]).unwrap_or_default(),
                    delete_slots: remove.map(|s| vec![s]).unwrap_or_default(),
                    ..Plan::default()
                })
            }
        }
    }

    /// Before a mutation: Unsealed, synced with the store, checkpoint not lagging (when required).
    pub(crate) async fn prepare_write(&self) -> Result<(), TijoriError> {
        self.refresh_locked().await?;
        if self.cfg.require_checkpoint {
            self.ensure_checkpoint()?;
        }
        Ok(())
    }

    /// Commits a plan (writer lock held, state synced).
    pub(crate) async fn commit_plan(&self, plan: Plan) -> Result<u64, CommitErr> {
        let (live_keys, old, mut heads, mut slots) = self.with_live(|l: &Live| {
            (
                l.keys.clone(),
                l.vault.clone(),
                l.heads.clone(),
                l.slots.clone(),
            )
        })?;
        let keys = plan
            .rekey
            .as_ref()
            .map_or(live_keys.clone(), |r| r.keys.clone());
        let counter = old.counter + 1;
        let now = self.now();
        let vid = old.vault_id;
        let mut upsert_heads = Vec::with_capacity(plan.heads.len());
        for mut h in plan.heads {
            h.updated_counter = counter;
            h.updated_at_ms = now;
            let h = Self::mac_head(&keys, &vid, h);
            heads.insert((h.scope, h.handle.clone()), h.clone());
            upsert_heads.push(h);
        }
        slots.retain(|s| !plan.delete_slots.contains(&s.slot_id));
        for s in &plan.upsert_slots {
            slots.retain(|x| x.slot_id != s.slot_id);
            slots.push(s.clone());
        }
        let mut v = old.clone();
        v.counter = counter;
        v.updated_at_ms = now;
        if let Some(r) = &plan.rekey {
            v.checkpoint_prev_pubkey = old.checkpoint_pubkey;
            v.checkpoint_pubkey = r.keys.checkpoint_pubkey();
            v.checkpoint_key_since = counter;
            v.host_root_nonce = r.host_root_nonce;
            v.host_root_ct.clone_from(&r.host_root_ct);
        }
        let v = Self::seal_record(&keys, v, heads.values(), slots.iter());
        let (ckpt, file) = self.make_checkpoint(&keys, &v);
        let batch = CommitBatch {
            vault: v.clone(),
            upsert_heads,
            insert_versions: plan.insert,
            destroy_versions: plan.destroy,
            rewrap_versions: plan.rewrap,
            upsert_slots: plan.upsert_slots,
            delete_slots: plan.delete_slots,
            checkpoint: ckpt,
        };
        match self.deps.store.commit(vid, old.counter, &batch).await {
            Ok(()) => {}
            Err(StoreError::CounterMismatch { .. }) => return Err(CommitErr::Retry),
            Err(e) => return Err(CommitErr::Fail(TijoriError::Store(e))),
        }
        // The commit is durable: move the cached state to it, then reload and re-verify everything.
        let written = self.with_live_mut(|l| {
            l.keys = keys.clone();
            l.vault = v.clone();
            l.heads = heads;
            l.slots = slots;
            l.checkpoint_written
        })?;
        let mk = Zeroizing::new(*keys.mk);
        match self.load_live(mk, vid, written).await {
            Ok((live, values)) => {
                let mut inner = self.inner();
                if matches!(inner.state, State::Unsealed(_)) {
                    inner.state = State::Unsealed(Box::new(live));
                    drop(inner);
                    self.scrubber.set_vault_values(values);
                }
            }
            Err(LoadFail::Quarantine(r)) => {
                return Err(CommitErr::Fail(self.quarantine(r, counter, counter)));
            }
            Err(LoadFail::Error(_)) => {
                // The store failed after the commit. Keep the committed values scrubbed now, and make the next
                // sync reload, so the verified metadata and the scrub set catch up with the rows.
                let _ = self.with_live_mut(|l| l.stale = true);
                for (key, values) in plan.scrub {
                    self.scrubber.set_vault_value(key, values);
                }
            }
        }
        self.emit(VaultEvent::Committed {
            counter,
            op: plan.op.unwrap_or(CommitOp::Put),
            scope: plan.scope,
            handle: plan.handle,
            version: plan.version,
            previous_version: plan.previous,
        });
        self.write_checkpoint_file(vid, counter, &file);
        Ok(counter)
    }

    /// Plans and commits `op`, re-planning after a lost CAS (another writer committed first).
    pub(crate) async fn mutate(&self, op: Op<'_>) -> Result<u64, TijoriError> {
        let mut attempts = 0;
        loop {
            let _w = self.writer.lock().await;
            self.prepare_write().await?;
            let plan = self.plan(&op).await?;
            match self.commit_plan(plan).await {
                Ok(c) => return Ok(c),
                Err(CommitErr::Retry) if attempts < 3 => attempts += 1,
                Err(CommitErr::Retry) => {
                    return Err(TijoriError::Store(StoreError::CounterMismatch {
                        actual: 0,
                    }));
                }
                Err(CommitErr::Fail(e)) => return Err(e),
            }
        }
    }

    pub(super) fn check_label(label: &str) -> Result<(), TijoriError> {
        if label.len() > MAX_LABEL {
            Err(TijoriError::Limits(LimitWhat::Label))
        } else {
            Ok(())
        }
    }

    /// A new handle: version 1, or `last + 1` reviving a tombstoned head.
    ///
    /// # Errors
    ///
    /// `AlreadyExists`, `InvalidPin(_)`, `Limits(_)`, `InvalidInput` (material does not fit the kind), state
    /// errors, `CheckpointLagging`, `Store(_)`.
    pub async fn put(&self, req: PutRequest) -> Result<u32, TijoriError> {
        Self::check_label(&req.label)?;
        req.material.validate(&req.kind)?;
        let pins = canonical_pins(&req.pins, &self.cfg.extra_shared_suffixes)?;
        self.mutate(Op::Put {
            req: &req,
            pins: &pins,
        })
        .await?;
        self.current_version(req.scope, &req.handle)
    }

    fn current_version(&self, scope: ScopeId, handle: &Handle) -> Result<u32, TijoriError> {
        self.with_live(|l| {
            l.heads
                .get(&(scope, handle.clone()))
                .map(|h| h.current_version)
        })?
        .ok_or(TijoriError::NotFound)
    }

    async fn replace(
        &self,
        op: CommitOp,
        scope: ScopeId,
        handle: &Handle,
        expected: Option<u32>,
        source: Source<'_>,
    ) -> Result<u32, TijoriError> {
        self.mutate(Op::Replace {
            op,
            scope,
            handle,
            expected,
            source,
        })
        .await?;
        self.current_version(scope, handle)
    }

    /// New material, same pins and label: version `v + 1`; the old DEK is destroyed.
    ///
    /// # Errors
    ///
    /// `NotFound`, `Tombstoned`, `VersionConflict`, `Integrity(_)` (a corrupt current version), `Limits(_)`,
    /// `InvalidInput`, state errors, `Store(_)`.
    pub async fn rotate(
        &self,
        scope: ScopeId,
        handle: &Handle,
        material: SecretMaterial,
        expected_version: Option<u32>,
    ) -> Result<u32, TijoriError> {
        self.replace(
            CommitOp::Rotate,
            scope,
            handle,
            expected_version,
            Source::New(&material),
        )
        .await
    }

    /// As `rotate`, but `VersionConflict{current}` unless the current version is `expected_version`.
    ///
    /// # Errors
    ///
    /// As [`Vault::rotate`].
    pub async fn cas_replace(
        &self,
        scope: ScopeId,
        handle: &Handle,
        expected_version: u32,
        material: SecretMaterial,
    ) -> Result<u32, TijoriError> {
        self.replace(
            CommitOp::CasReplace,
            scope,
            handle,
            Some(expected_version),
            Source::New(&material),
        )
        .await
    }

    /// Commits an OAuth2 refresh (CAS on `expected_version`); a `None` refresh token keeps the old one.
    ///
    /// # Errors
    ///
    /// As [`Vault::rotate`]; `KindMismatch` for a non-OAuth2 secret.
    pub async fn oauth2_commit_refresh(
        &self,
        scope: ScopeId,
        handle: &Handle,
        expected_version: u32,
        update: OAuth2Update,
    ) -> Result<u32, TijoriError> {
        self.replace(
            CommitOp::OAuth2Refresh,
            scope,
            handle,
            Some(expected_version),
            Source::OAuth(&update),
        )
        .await
    }

    /// Same material under new pins (and label): version `v + 1` with a fresh DEK; the old one is destroyed.
    ///
    /// # Errors
    ///
    /// As [`Vault::rotate`]; `InvalidPin(_)`.
    pub async fn repin(
        &self,
        scope: ScopeId,
        handle: &Handle,
        pins: Vec<PinSpec>,
        label: Option<String>,
        expected_version: Option<u32>,
    ) -> Result<u32, TijoriError> {
        if let Some(l) = &label {
            Self::check_label(l)?;
        }
        let pins = canonical_pins(&pins, &self.cfg.extra_shared_suffixes)?;
        self.mutate(Op::Repin {
            scope,
            handle,
            pins: &pins,
            label: label.as_deref(),
            expected: expected_version,
        })
        .await?;
        self.current_version(scope, handle)
    }

    /// Tombstones a handle (`min = current + 1`) and destroys every DEK; the head is kept forever.
    ///
    /// # Errors
    ///
    /// `NotFound`, `Tombstoned`, `VersionConflict`, state errors, `Store(_)`.
    pub async fn delete(
        &self,
        scope: ScopeId,
        handle: &Handle,
        expected_version: Option<u32>,
    ) -> Result<(), TijoriError> {
        self.mutate(Op::Delete {
            scope,
            handle,
            expected: expected_version,
        })
        .await
        .map(|_| ())
    }

    /// Slot changes. The new slot is made under the writer lock from the live MK, so a rekey cannot replace the
    /// MK between making the slot and committing it. After a lost CAS the refresh in `prepare_write` re-verifies
    /// the vault row under this MK; a rekey by another process fails that check, so a retried commit still wraps
    /// the live MK.
    async fn mutate_slots(
        &self,
        op: CommitOp,
        new: Option<NewSlot>,
        remove: Option<SlotId>,
    ) -> Result<Option<SlotId>, TijoriError> {
        let _w = self.writer.lock().await;
        self.prepare_write().await?;
        if let Some(id) = remove
            && op == CommitOp::ChangePassphrase
            && !self.with_live(|l| {
                l.slots
                    .iter()
                    .any(|s| s.slot_id == id && s.kind == SlotKind::Passphrase)
            })?
        {
            return Err(TijoriError::NotFound);
        }
        let (vid, mk) =
            self.with_live(|l| (l.vault.vault_id, zeroize::Zeroizing::new(*l.keys.mk)))?;
        let rec = match new {
            Some(n) => Some(self.make_slot(&vid, &mk, n).await?),
            None => None,
        };
        drop(mk);
        let mut attempts = 0;
        let result = loop {
            let planned = self
                .plan(&Op::Slots {
                    op,
                    add: rec.as_ref(),
                    remove,
                })
                .await;
            let committed = match planned {
                Ok(plan) => self.commit_plan(plan).await,
                Err(e) => Err(CommitErr::Fail(e)),
            };
            match committed {
                Ok(_) => break Ok(()),
                Err(CommitErr::Retry) if attempts < 3 => {
                    attempts += 1;
                    if let Err(e) = self.prepare_write().await {
                        break Err(e);
                    }
                }
                Err(CommitErr::Retry) => {
                    break Err(TijoriError::Store(StoreError::CounterMismatch {
                        actual: 0,
                    }));
                }
                Err(CommitErr::Fail(e)) => break Err(e),
            }
        };
        if result.is_err()
            && let Some(r) = &rec
            && r.kind == SlotKind::Keychain
        {
            self.forget_keychain_item(&vid, &r.slot_id).await;
        }
        result.map(|()| rec.map(|r| r.slot_id))
    }

    /// Adds a key slot.
    ///
    /// # Errors
    ///
    /// `Limits(Slots)` beyond 16 slots; slot creation errors; state errors; `Store(_)`.
    pub async fn add_slot(&self, slot: NewSlot) -> Result<SlotId, TijoriError> {
        self.mutate_slots(CommitOp::SlotAdd, Some(slot), None)
            .await?
            .ok_or(TijoriError::NotFound)
    }

    /// Removes a key slot (refused for the last one).
    ///
    /// # Errors
    ///
    /// `NotFound`, `Limits(Slots)`, state errors, `Store(_)`.
    pub async fn remove_slot(&self, slot: SlotId) -> Result<(), TijoriError> {
        let vid = self.vault_id().ok_or(TijoriError::Uninitialized)?;
        let was_keychain = self.with_live(|l| {
            l.slots
                .iter()
                .any(|s| s.slot_id == slot && s.kind == SlotKind::Keychain)
        })?;
        self.mutate_slots(CommitOp::SlotRemove, None, Some(slot))
            .await?;
        if was_keychain {
            self.forget_keychain_item(&vid, &slot).await;
        }
        Ok(())
    }

    /// Replaces a passphrase slot by a new one (add + remove in one commit); returns the new slot id.
    ///
    /// # Errors
    ///
    /// `NotFound` (no such passphrase slot), slot creation errors, state errors, `Store(_)`.
    pub async fn change_passphrase(
        &self,
        slot: SlotId,
        label: String,
        passphrase: SecretString,
        params: Option<crate::kdf::Argon2Params>,
    ) -> Result<SlotId, TijoriError> {
        self.mutate_slots(
            CommitOp::ChangePassphrase,
            Some(NewSlot::Passphrase {
                label,
                passphrase,
                params,
            }),
            Some(slot),
        )
        .await?
        .ok_or(TijoriError::NotFound)
    }
}
