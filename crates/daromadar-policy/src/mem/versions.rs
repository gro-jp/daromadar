//! `MemPolicyVersionStore` (spec 07 §9.1, §9.5).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use daromadar_types::canon;
use daromadar_types::control_mac::{ControlMacKey, ControlTable, MacStatus};
use daromadar_types::{IdGen, PolicyVersionId};

use super::{PROGRAM_LIMIT_EXCEEDED, backend};
use crate::error::StoreError;
use crate::facts::PolicyAuditFact;
use crate::versions::{
    NewPolicyVersion, PolicyVersionInfo, PolicyVersionStore, StoredPolicyVersion, activated_preset,
    version_digest,
};
use crate::vocab::PolicyHash;

/// One `daromadar.policy_versions` row. `stored.info.mac` is not a column: reads set it from verification.
#[derive(Clone, Debug)]
struct VersionRow {
    stored: StoredPolicyVersion,
    control_mac: Option<[u8; 32]>,
}

/// The policy version store's state, without its lock (see the [module docs](crate::mem)).
#[derive(Debug, Default)]
pub struct MemPolicyVersionState {
    /// In `version_no` order (`rows[i].version_no == i + 1`).
    rows: Vec<VersionRow>,
    reported: BTreeSet<PolicyVersionId>,
    facts: Vec<PolicyAuditFact>,
}

impl MemPolicyVersionState {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// [`PolicyVersionStore::record_and_activate`]; `ids` names a new row.
    ///
    /// # Errors
    ///
    /// `KeyUnavailable` while `mac` is sealed, unless `v.builtin`; nothing is written then.
    pub fn record_and_activate(
        &mut self,
        v: &NewPolicyVersion,
        mac: &dyn ControlMacKey,
        ids: &dyn IdGen,
    ) -> Result<PolicyVersionInfo, StoreError> {
        let sealed = mac.mac(ControlTable::PolicyVersions, &[0; 32]).is_none();
        if sealed && !v.builtin {
            return Err(StoreError::KeyUnavailable);
        }
        if let Some(idx) = self.rows.iter().position(|r| r.stored.info.hash == v.hash) {
            let status = self.status(idx, mac)?;
            if self.rows[idx].stored.info.active {
                return Ok(self.info(idx, status));
            }
            // Spec 07 §9.5: nothing is activated from a row whose MAC does not verify, unless it is the
            // built-in bundle's NULL-MAC row and the request is for the built-in bundle. A NULL-MAC row
            // counts as built-in only when its hash and its Cedar text equal the built-in request's (the
            // bundle compiled in this process); the hash already matched above.
            let row = &self.rows[idx];
            let null_mac = row.control_mac.is_none();
            let builtin_row = v.builtin && null_mac && row.stored.cedar_text == v.cedar_text;
            if status == MacStatus::Valid || builtin_row {
                self.activate(idx, v);
            } else if null_mac {
                // A NULL MAC on a row that is not the built-in bundle: asked for as a file policy, or its
                // text is not the built-in's. Knowing the MAC is NULL needs no key, so this is reported
                // while sealed too.
                self.report(idx, MacStatus::Missing);
            }
            return Ok(self.info(idx, status));
        }
        let version_no =
            u32::try_from(self.rows.len() + 1).map_err(|_| backend(PROGRAM_LIMIT_EXCEEDED))?;
        let stored = StoredPolicyVersion {
            info: PolicyVersionInfo {
                policy_version_id: PolicyVersionId::generate(ids),
                version_no,
                hash: v.hash,
                created_at_ms: v.at_ms,
                active: false,
                mac: MacStatus::Missing,
            },
            source_toml: v.source_toml.clone(),
            cedar_files: v.cedar_files.clone(),
            cedar_text: v.cedar_text.clone(),
            warnings: v.warnings.clone(),
            loaded_by: v.loaded_by,
            activated_at_ms: None,
            deactivated_at_ms: None,
        };
        let control_mac = if v.builtin {
            None
        } else {
            let digest = version_digest(&stored).map_err(|_| backend(PROGRAM_LIMIT_EXCEEDED))?;
            Some(
                mac.mac(ControlTable::PolicyVersions, &digest)
                    .ok_or(StoreError::KeyUnavailable)?,
            )
        };
        self.rows.push(VersionRow {
            stored,
            control_mac,
        });
        let idx = self.rows.len() - 1;
        self.activate(idx, v);
        let status = self.status(idx, mac)?;
        Ok(self.info(idx, status))
    }

    /// [`PolicyVersionStore::active`].
    ///
    /// # Errors
    ///
    /// None in memory (the signature matches the store's).
    pub fn active(
        &mut self,
        mac: &dyn ControlMacKey,
    ) -> Result<Option<PolicyVersionInfo>, StoreError> {
        let Some(idx) = self.rows.iter().position(|r| r.stored.info.active) else {
            return Ok(None);
        };
        let status = self.status(idx, mac)?;
        Ok(Some(self.info(idx, status)))
    }

    /// [`PolicyVersionStore::get`].
    ///
    /// # Errors
    ///
    /// None in memory (the signature matches the store's).
    pub fn get(
        &mut self,
        hash: &PolicyHash,
        mac: &dyn ControlMacKey,
    ) -> Result<Option<StoredPolicyVersion>, StoreError> {
        let Some(idx) = self.rows.iter().position(|r| r.stored.info.hash == *hash) else {
            return Ok(None);
        };
        let status = self.status(idx, mac)?;
        let mut stored = self.rows[idx].stored.clone();
        stored.info.mac = status;
        Ok(Some(stored))
    }

    /// [`PolicyVersionStore::list`]: newest first.
    ///
    /// # Errors
    ///
    /// None in memory (the signature matches the store's).
    pub fn list(
        &mut self,
        limit: u32,
        mac: &dyn ControlMacKey,
    ) -> Result<Vec<PolicyVersionInfo>, StoreError> {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut out = Vec::new();
        for idx in (0..self.rows.len()).rev().take(limit) {
            let status = self.status(idx, mac)?;
            out.push(self.info(idx, status));
        }
        Ok(out)
    }

    /// Every fact recorded so far.
    pub fn facts(&self) -> &[PolicyAuditFact] {
        &self.facts
    }

    /// Takes the facts recorded since the last drain.
    pub fn drain_facts(&mut self) -> Vec<PolicyAuditFact> {
        std::mem::take(&mut self.facts)
    }

    fn info(&self, idx: usize, mac: MacStatus) -> PolicyVersionInfo {
        PolicyVersionInfo {
            mac,
            ..self.rows[idx].stored.info
        }
    }

    /// Verifies a row's MAC over its recomputed digest; an `Invalid` row records `ControlMacInvalid` once.
    /// A NULL MAC reads `Missing` and records nothing here: on a read it may be the built-in bundle's row
    /// (§9.5), which the caller accepts only when hash and text equal `builtin_balanced` compiled in this
    /// process. `record_and_activate` reports it when it is asked for and is not the built-in bundle.
    fn status(&mut self, idx: usize, mac: &dyn ControlMacKey) -> Result<MacStatus, StoreError> {
        let row = &self.rows[idx];
        let digest = version_digest(&row.stored).map_err(|_| backend(PROGRAM_LIMIT_EXCEEDED))?;
        let status = mac.verify(
            ControlTable::PolicyVersions,
            &digest,
            row.control_mac.as_ref(),
        );
        if status == MacStatus::Invalid {
            self.report(idx, status);
        }
        Ok(status)
    }

    /// Records `ControlMacInvalid` for row `idx`, once per row.
    fn report(&mut self, idx: usize, status: MacStatus) {
        let id = self.rows[idx].stored.info.policy_version_id;
        if self.reported.insert(id) {
            self.facts.push(PolicyAuditFact::ControlMacInvalid {
                table: ControlTable::PolicyVersions,
                row_id: id.as_uuid(),
                status,
            });
        }
    }

    /// Makes row `idx` the active one and records `PolicyActivated`.
    fn activate(&mut self, idx: usize, v: &NewPolicyVersion) {
        let previous = self.rows.iter().position(|r| r.stored.info.active);
        let previous_info = previous.map(|p| self.rows[p].stored.info);
        if let Some(p) = previous {
            let old = &mut self.rows[p].stored;
            old.info.active = false;
            old.deactivated_at_ms = Some(v.at_ms);
        }
        let row = &mut self.rows[idx].stored;
        row.info.active = true;
        row.activated_at_ms = Some(v.at_ms);
        self.facts.push(PolicyAuditFact::PolicyActivated {
            policy_version_id: row.info.policy_version_id,
            version_no: row.info.version_no,
            hash: row.info.hash,
            previous_hash: previous_info.map(|i| i.hash),
            toml_digest: canon::sha256(row.source_toml.as_bytes()),
            previous_version_id: previous_info.map(|i| i.policy_version_id),
            preset: activated_preset(&v.preset).to_owned(),
            source: v.source,
            warnings: u32::try_from(row.warnings.len()).unwrap_or(u32::MAX),
        });
    }

    /// Edits a stored row directly, as a database writer would (spec 14 ADV-04a); `false` when no row has
    /// this id. Test helper (feature `test-util`).
    #[cfg(any(test, feature = "test-util"))]
    pub fn tamper(
        &mut self,
        id: PolicyVersionId,
        t: &crate::contract::PolicyVersionTamper,
    ) -> bool {
        use crate::contract::PolicyVersionTamper;
        let Some(row) = self
            .rows
            .iter_mut()
            .find(|r| r.stored.info.policy_version_id == id)
        else {
            return false;
        };
        match t {
            PolicyVersionTamper::CedarText(text) => row.stored.cedar_text.clone_from(text),
            PolicyVersionTamper::SourceToml(text) => row.stored.source_toml.clone_from(text),
            PolicyVersionTamper::CedarFiles(files) => row.stored.cedar_files.clone_from(files),
            PolicyVersionTamper::ControlMac(m) => row.control_mac = *m,
        }
        true
    }
}

/// The in-memory [`PolicyVersionStore`]: a [`MemPolicyVersionState`] behind one mutex, with its
/// control-MAC key and the id generator that names new rows.
pub struct MemPolicyVersionStore {
    state: Mutex<MemPolicyVersionState>,
    mac: Arc<dyn ControlMacKey>,
    ids: Arc<dyn IdGen>,
}

impl std::fmt::Debug for MemPolicyVersionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemPolicyVersionStore")
            .finish_non_exhaustive()
    }
}

impl MemPolicyVersionStore {
    /// An empty store that MACs and verifies rows with `mac` (spec 07 §9.5) and names rows with `ids`.
    pub fn new(mac: Arc<dyn ControlMacKey>, ids: Arc<dyn IdGen>) -> Self {
        MemPolicyVersionStore {
            state: Mutex::new(MemPolicyVersionState::new()),
            mac,
            ids,
        }
    }

    /// Every fact recorded so far.
    pub fn facts(&self) -> Vec<PolicyAuditFact> {
        super::lock(&self.state).facts().to_vec()
    }

    /// See [`MemPolicyVersionState::tamper`]. Test helper (feature `test-util`).
    #[cfg(any(test, feature = "test-util"))]
    pub fn tamper(&self, id: PolicyVersionId, t: &crate::contract::PolicyVersionTamper) -> bool {
        super::lock(&self.state).tamper(id, t)
    }
}

#[async_trait::async_trait]
impl PolicyVersionStore for MemPolicyVersionStore {
    async fn record_and_activate(
        &self,
        v: NewPolicyVersion,
    ) -> Result<PolicyVersionInfo, StoreError> {
        super::lock(&self.state).record_and_activate(&v, self.mac.as_ref(), self.ids.as_ref())
    }

    async fn active(&self) -> Result<Option<PolicyVersionInfo>, StoreError> {
        super::lock(&self.state).active(self.mac.as_ref())
    }

    async fn get(&self, hash: &PolicyHash) -> Result<Option<StoredPolicyVersion>, StoreError> {
        super::lock(&self.state).get(hash, self.mac.as_ref())
    }

    async fn list(&self, limit: u32) -> Result<Vec<PolicyVersionInfo>, StoreError> {
        super::lock(&self.state).list(limit, self.mac.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use daromadar_types::control_mac::FakeControlMacKey;
    use daromadar_types::{ActorId, SeededIdGen};

    use super::*;
    use crate::contract::PolicyVersionTamper;
    use crate::versions::ActivationSource;

    #[test]
    fn state_drain_and_tamper_unknown() {
        let key = FakeControlMacKey::new([1; 32]);
        let ids = SeededIdGen::new(1);
        let mut state = MemPolicyVersionState::new();
        let v = NewPolicyVersion {
            hash: PolicyHash([1; 32]),
            source_toml: String::new(),
            cedar_files: vec![],
            cedar_text: String::new(),
            warnings: vec![],
            loaded_by: ActorId::from_uuid(uuid::Uuid::nil()),
            at_ms: 0,
            preset: "balanced".into(),
            source: ActivationSource::Startup,
            builtin: false,
        };
        let info = state.record_and_activate(&v, &key, &ids).unwrap();
        assert_eq!(info.mac, MacStatus::Valid);
        assert_eq!(state.drain_facts().len(), 1);
        assert!(state.facts().is_empty());
        let ghost = PolicyVersionId::from_uuid(uuid::Uuid::nil());
        assert!(!state.tamper(ghost, &PolicyVersionTamper::ControlMac(None)));
        let store = MemPolicyVersionStore::new(Arc::new(key), Arc::new(ids));
        assert_eq!(format!("{store:?}"), "MemPolicyVersionStore { .. }");
    }
}
