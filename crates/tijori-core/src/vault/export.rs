//! Export and import (feature `age`, spec 04 §17.1). An export is an age file whose plaintext is
//! `canon(1 "tijori.export.v1", 2 source vault_id, 3 counter u64, 4 exported_at_ms, 5* entry)`, one entry
//! `canon(1 "tijori.export-entry.v1", 2 scope, 3 handle, 4 kind u8, 5 kind_param, 6 pins, 7 label, 8 material)`
//! per live current version. It is a plaintext-equivalent copy of every secret: whoever holds the identity or the
//! passphrase holds the secrets. Import validates every entry, then applies them all as one commit.

use std::collections::BTreeSet;

use super::Vault;
use super::write::{CommitErr, Plan, new_head};
use crate::age_crypt::{AgeIdentity, AgeRecipient, encrypt_to_passphrase, open_with};
use crate::canon::{Reader, Writer};
use crate::error::{AgeErrorKind, LimitWhat, QuarantineReason, StoreError, TijoriError};
use crate::events::CommitOp;
use crate::ids::{Handle, ScopeId};
use crate::material::{SecretKind, SecretMaterial};
use crate::pins::{PinSpec, canonical_pins};
use crate::secret::SecretString;

const EXPORT_LABEL: &str = "tijori.export.v1";
const ENTRY_LABEL: &str = "tijori.export-entry.v1";
/// Largest entry: a 64 KiB material encoding, 16 pins, a 200-byte label and a handle.
const MAX_ENTRY: usize = 96 * 1024;
/// Largest export plaintext an import accepts.
const MAX_BUNDLE: usize = 256 * 1024 * 1024;
/// Largest canonical pin.
const MAX_PIN: usize = 2048;

/// Where an export is encrypted to.
#[derive(Debug)]
pub enum ExportTarget {
    /// An X25519 recipient (`age1…`).
    Recipient(String),
    /// A passphrase (age's scrypt recipient; age calibrates the work factor to about one second).
    Passphrase(SecretString),
}

/// What opens an export.
#[derive(Debug)]
pub enum ImportKey<'a> {
    /// The identity of the export's recipient.
    Identity(&'a AgeIdentity),
    /// The export's passphrase.
    Passphrase(SecretString),
}

/// What import does with a handle that already has a live secret.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OnConflict {
    /// Keep the existing secret.
    Skip,
    /// Store the imported secret as the next version (its pins, label and kind); the old version is destroyed.
    Replace,
    /// Refuse the whole import with `AlreadyExists`.
    Fail,
}

/// Import options.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ImportPolicy {
    /// What to do with a handle that already has a live secret.
    pub on_conflict: OnConflict,
}

/// The result of an import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportReport {
    /// The counter of the import's commit; `None` when every entry was skipped (no commit).
    pub counter: Option<u64>,
    /// New handles (or tombstoned handles revived).
    pub imported: usize,
    /// Live handles replaced (`OnConflict::Replace`).
    pub replaced: usize,
    /// Live handles kept (`OnConflict::Skip`).
    pub skipped: usize,
}

/// Where `export` encrypts to, after the recipient parsed.
enum To {
    Recipient(AgeRecipient),
    Passphrase(SecretString),
}

/// One validated entry of an export.
struct Entry {
    scope: ScopeId,
    handle: Handle,
    kind: SecretKind,
    pins: Vec<String>,
    label: String,
    material: SecretMaterial,
}

fn bad_bundle() -> TijoriError {
    TijoriError::InvalidInput("import bundle")
}

/// A canonical pin back as a spec, so that import canonicalises it again under this vault's rules.
fn pin_spec(pin: &str) -> PinSpec {
    match pin.strip_prefix("env:") {
        Some(name) => PinSpec::EnvVar {
            name: name.to_owned(),
        },
        None => PinSpec::Origin {
            url: pin.to_owned(),
            allow_subdomains: pin.contains("://*."),
            insecure_loopback: pin.starts_with("http://"),
        },
    }
}

fn decode_entry(data: &[u8], extra_suffixes: &[String]) -> Result<Entry, TijoriError> {
    let mut r = Reader::open(data, ENTRY_LABEL, MAX_ENTRY).map_err(|_| bad_bundle())?;
    let scope = ScopeId(r.uuid(2).map_err(|_| bad_bundle())?);
    let handle = Handle::parse(r.str(3, 256).map_err(|_| bad_bundle())?)?;
    let code = r.u8(4).map_err(|_| bad_bundle())?;
    let kind_param = r.str(5, 256).map_err(|_| bad_bundle())?;
    let pins = r.str_list(6, 64, MAX_PIN).map_err(|_| bad_bundle())?;
    let label = r.str(7, MAX_ENTRY).map_err(|_| bad_bundle())?;
    let material =
        SecretMaterial::decode(r.field(8).map_err(|_| bad_bundle())?).map_err(|_| bad_bundle())?;
    r.finish().map_err(|_| bad_bundle())?;
    let kind = SecretKind::from_code(code, kind_param).ok_or_else(bad_bundle)?;
    material.validate(&kind)?;
    if material.kind_param(&kind) != kind_param {
        return Err(bad_bundle());
    }
    super::Vault::check_label(label)?;
    let specs: Vec<PinSpec> = pins.iter().map(|p| pin_spec(p)).collect();
    let pins = canonical_pins(&specs, extra_suffixes)?;
    Ok(Entry {
        scope,
        handle,
        kind,
        pins,
        label: label.to_owned(),
        material,
    })
}

fn decode_bundle(plaintext: &[u8], extra_suffixes: &[String]) -> Result<Vec<Entry>, TijoriError> {
    let mut r = Reader::open(plaintext, EXPORT_LABEL, MAX_BUNDLE).map_err(|_| bad_bundle())?;
    r.uuid(2).map_err(|_| bad_bundle())?;
    r.u64(3).map_err(|_| bad_bundle())?;
    r.i64(4).map_err(|_| bad_bundle())?;
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    while r.next_is(5) {
        let e = decode_entry(r.field(5).map_err(|_| bad_bundle())?, extra_suffixes)?;
        if !seen.insert((e.scope, e.handle.clone())) {
            return Err(TijoriError::InvalidInput(
                "duplicate handle in import bundle",
            ));
        }
        entries.push(e);
    }
    r.finish().map_err(|_| bad_bundle())?;
    Ok(entries)
}

impl Vault {
    /// Exports every live current version as an age file (spec 04 §17.1), encrypted to an X25519 recipient or to
    /// a passphrase. Requires Unsealed. The rows are read consistently and verified again under the keys in
    /// memory before any payload is opened; a version that fails its check refuses the export (`Integrity(_)`):
    /// delete or rotate it first. An export emits no event and passes no `UseGate`: a host that offers it records
    /// it itself. The bytes are the binary age format; the caller writes them with mode 0600. The age work runs on
    /// the calling thread after the vault lock is released; a passphrase costs about one second of scrypt work
    /// (age tunes it to the machine), so an async host calls this where blocking is acceptable.
    ///
    /// # Errors
    ///
    /// The recipient's parse error; state errors; `Quarantined(_)` when the rows no longer verify;
    /// `Integrity(_)`; `Store(_)`; `Age(Io(_))`.
    pub async fn export(&self, target: ExportTarget) -> Result<Vec<u8>, TijoriError> {
        let to = match target {
            ExportTarget::Recipient(r) => To::Recipient(AgeRecipient::parse(&r)?),
            ExportTarget::Passphrase(p) => To::Passphrase(p),
        };
        let plaintext = self.export_plaintext().await?;
        let mut out = Vec::with_capacity(plaintext.len() + 1024);
        match &to {
            To::Recipient(r) => crate::age_crypt::age_encrypt_to(r, &mut &plaintext[..], &mut out)?,
            To::Passphrase(p) => encrypt_to_passphrase(p, &mut &plaintext[..], &mut out)?,
        };
        Ok(out)
    }

    /// The export plaintext: one consistent read of the rows, verified under the keys in memory, every live
    /// current version opened.
    async fn export_plaintext(&self) -> Result<zeroize::Zeroizing<Vec<u8>>, TijoriError> {
        let _guard = self.writer.lock().await;
        self.refresh_locked().await?;
        let (mk, vid, cached) = self.with_live(|l| {
            (
                zeroize::Zeroizing::new(*l.keys.mk),
                l.vault.vault_id,
                l.vault.counter,
            )
        })?;
        let rows = self.read_rows(vid).await?;
        let counter = rows.vault.as_ref().map_or(0, |v| v.counter);
        // The refresh above saw `cached`; a lower counter now is a rollback between the two reads (spec 04 §5).
        if counter < cached {
            return Err(self.quarantine(QuarantineReason::RollbackDetected, counter, cached));
        }
        let keys = match Self::verify_rows(mk, vid, &rows) {
            Ok(k) => k,
            Err(r) => return Err(self.quarantine(r, counter, cached)),
        };
        let mut w = Writer::new(EXPORT_LABEL);
        w.uuid(2, &vid.0).u64(3, counter).i64(4, self.now());
        for (h, row) in rows.heads.iter().zip(&rows.versions) {
            if h.tombstoned {
                continue;
            }
            let m = self
                .open_version(&keys, &vid, h, row.as_ref())
                .map_err(|what| self.integrity(h.scope, &h.handle, what, false))?;
            // `open_version` succeeded, so the row exists (§11.2 step 4).
            let Some(row) = row else { continue };
            let enc = m.encode()?;
            let mut e = Writer::new(ENTRY_LABEL);
            e.uuid(2, &h.scope.0)
                .str(3, h.handle.as_str())
                .u8(4, row.kind)
                .str(5, &row.kind_param)
                .str_list(6, &row.pins)
                .str(7, &row.label)
                .bytes(8, &enc);
            w.bytes(5, &e.finish());
        }
        Ok(w.finish())
    }

    /// Imports an export (spec 04 §17.1): decrypts it, validates every entry (handle, kind and material, label,
    /// pins canonicalised again under this vault's rules), then applies all entries as ONE commit
    /// (`CommitOp::Import`) as new versions; version numbers are not preserved. Requires Unsealed. Decryption
    /// runs on the calling thread before the vault lock is taken; a passphrase bundle costs about one second of
    /// scrypt work.
    ///
    /// # Errors
    ///
    /// State errors; `Age(NoMatchingIdentity | Header | Payload)`; `Limits(Material)` for a plaintext over
    /// 256 MiB; `InvalidInput`, `InvalidHandle`, `InvalidPin(_)`, `Limits(_)` for an entry that does not
    /// validate (nothing is applied); `AlreadyExists` with `OnConflict::Fail`; `CheckpointLagging`; `Store(_)`.
    pub async fn import(
        &self,
        bundle: &[u8],
        key: ImportKey<'_>,
        policy: ImportPolicy,
    ) -> Result<ImportReport, TijoriError> {
        self.with_live(|_| ())?;
        let opened = match &key {
            ImportKey::Identity(id) => open_with(id.inner(), bundle, MAX_BUNDLE),
            ImportKey::Passphrase(p) => {
                let id = ::age::scrypt::Identity::new(::age::secrecy::SecretString::from(
                    p.expose().to_owned(),
                ));
                open_with(&id, bundle, MAX_BUNDLE)
            }
        };
        let plaintext = opened.map_err(|e| match e {
            TijoriError::Age(AgeErrorKind::Io(std::io::ErrorKind::FileTooLarge)) => {
                TijoriError::Limits(LimitWhat::Material)
            }
            e => e,
        })?;
        let entries = decode_bundle(&plaintext, &self.cfg.extra_shared_suffixes)?;
        drop(plaintext);
        let mut attempts = 0;
        loop {
            let _w = self.writer.lock().await;
            self.prepare_write().await?;
            let (plan, mut report) = self.plan_import(&entries, policy)?;
            if plan.insert.is_empty() {
                return Ok(report);
            }
            match self.commit_plan(plan).await {
                Ok(c) => {
                    report.counter = Some(c);
                    return Ok(report);
                }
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

    fn plan_import(
        &self,
        entries: &[Entry],
        policy: ImportPolicy,
    ) -> Result<(Plan, ImportReport), TijoriError> {
        let (keys, vault, heads) =
            self.with_live(|l| (l.keys.clone(), l.vault.clone(), l.heads.clone()))?;
        let mut plan = Plan {
            op: Some(CommitOp::Import),
            ..Plan::default()
        };
        let mut report = ImportReport {
            counter: None,
            imported: 0,
            replaced: 0,
            skipped: 0,
        };
        let mut extra = Vec::new();
        for e in entries {
            let key = (e.scope, e.handle.clone());
            let version = match heads.get(&key) {
                Some(h) if !h.tombstoned => match policy.on_conflict {
                    OnConflict::Skip => {
                        report.skipped += 1;
                        continue;
                    }
                    OnConflict::Fail => return Err(TijoriError::AlreadyExists),
                    OnConflict::Replace => {
                        plan.destroy
                            .push((e.scope, e.handle.clone(), h.current_version));
                        report.replaced += 1;
                        h.current_version + 1
                    }
                },
                Some(h) => {
                    report.imported += 1;
                    h.min_version
                }
                None => {
                    report.imported += 1;
                    1
                }
            };
            let kind = e.kind.code();
            plan.insert.push(self.seal_version(
                &keys,
                &vault.vault_id,
                e.scope,
                &e.handle,
                version,
                (
                    kind,
                    e.material.kind_param(&e.kind),
                    e.pins.clone(),
                    e.label.clone(),
                ),
                &e.material,
                vault.counter + 1,
            )?);
            plan.heads.push(new_head(e.scope, &e.handle, version, kind));
            let values = e.material.scrub_values();
            extra.extend(values.iter().cloned());
            plan.scrub.push((key, Some(values)));
        }
        if self.scrubber.would_exceed(None, &extra) {
            return Err(TijoriError::Limits(LimitWhat::ScrubPatterns));
        }
        Ok((plan, report))
    }
}
