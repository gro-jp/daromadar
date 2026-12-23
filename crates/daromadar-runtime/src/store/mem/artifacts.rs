//! `ArtifactRecordStore` on [`MemControlStore`] (spec 13 §6.3, §12, §13): the row-level records of the files under
//! `<data>/artifacts/`, which the daemon adapts to spec 16's tool-facing `ArtifactStore`. The file is written and
//! fsynced before its row is inserted; this store never touches files.
//!
//! The methods are inherent and crate-private, with the trait's signatures; the `impl ArtifactRecordStore for
//! MemControlStore` that delegates to them lands with the contract cases.

use daromadar_types::{ArtifactId, CallId, EpochMs, RunId, WorkspaceId};

use super::MemState;
use super::control::{MemControlStore, Planned};
use super::turns::{constraint, not_found};
use crate::store::error::{Sha256, StoreError, StoreResult};
use crate::store::{ArtifactRecord, Emit, NewArtifact, artifact_path};

/// Spec 13's `^[a-z0-9.+-]+/[a-z0-9.+-]+$` (`artifacts.mime`).
fn is_mime(text: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".+-".contains(&b))
    };
    text.split_once('/')
        .is_some_and(|(kind, sub)| part(kind) && part(sub))
}

/// The checks of a new row in PostgreSQL's order: the `CHECK`s the input can break (name order; the path is derived
/// and always matches), the primary key, then the foreign keys in creation order (workspace, run, source call), each
/// within the row's workspace.
fn check_artifact(st: &MemState, a: &NewArtifact) -> StoreResult<()> {
    if a.label.as_ref().is_some_and(|l| l.chars().count() > 300) {
        return Err(constraint("artifacts_label_check"));
    }
    if !is_mime(&a.mime) {
        return Err(constraint("artifacts_mime_check"));
    }
    if st.artifacts.contains_key(&a.artifact_id) {
        return Err(StoreError::AlreadyExists {
            entity: "artifacts",
        });
    }
    let ws = a.workspace_id;
    if !st.workspaces.contains_key(&ws) {
        return Err(constraint("artifacts_workspace_id_fkey"));
    }
    if a.run_id
        .is_some_and(|run| !st.runs.get(&run).is_some_and(|r| r.workspace_id == ws))
    {
        return Err(constraint("artifacts_workspace_id_run_id_fkey"));
    }
    if a.source_call_id
        .is_some_and(|call| !st.calls.get(&call).is_some_and(|c| c.workspace_id == ws))
    {
        return Err(constraint("artifacts_workspace_id_source_call_id_fkey"));
    }
    Ok(())
}

#[allow(
    dead_code,
    reason = "the ArtifactRecordStore impl that delegates to these lands with the contract cases (M2 plan, P06b decision)"
)]
impl MemControlStore {
    /// `ArtifactRecordStore::insert_artifact`: the row with `path` derived from `sha256` and `created_at_ms = now`,
    /// and `emit`, one transaction.
    pub(crate) async fn insert_artifact(
        &self,
        a: NewArtifact,
        emit: Emit,
    ) -> StoreResult<ArtifactRecord> {
        self.transact(a.workspace_id, move |st| {
            check_artifact(st, &a)?;
            let row = ArtifactRecord {
                artifact_id: a.artifact_id,
                workspace_id: a.workspace_id,
                run_id: a.run_id,
                source_call_id: a.source_call_id,
                path: artifact_path(&a.sha256),
                sha256: a.sha256,
                size_bytes: a.size_bytes,
                mime: a.mime,
                sensitivity: a.sensitivity,
                taint: a.taint,
                label: a.label,
                created_at_ms: a.now,
                expires_at_ms: a.expires_at_ms,
                deleted_at_ms: None,
            };
            let stored = row.clone();
            Ok(Planned::write(row, emit, move |st: &mut MemState| {
                st.artifacts.insert(stored.artifact_id, stored);
            }))
        })
    }

    /// `ArtifactRecordStore::artifact`: the row of `ws`, deleted or not; another workspace's row is `NotFound`.
    pub(crate) async fn artifact(
        &self,
        ws: WorkspaceId,
        id: ArtifactId,
    ) -> StoreResult<ArtifactRecord> {
        self.state()
            .artifacts
            .get(&id)
            .filter(|a| a.workspace_id == ws)
            .cloned()
            .ok_or_else(|| not_found("artifact"))
    }

    /// `ArtifactRecordStore::artifacts_for_run`: every row of the run, oldest first.
    pub(crate) async fn artifacts_for_run(&self, run: RunId) -> StoreResult<Vec<ArtifactRecord>> {
        let st = self.state();
        let mut rows: Vec<ArtifactRecord> = st
            .artifacts
            .values()
            .filter(|a| a.run_id == Some(run))
            .cloned()
            .collect();
        rows.sort_by_key(|a| (a.created_at_ms, a.artifact_id));
        Ok(rows)
    }

    /// `ArtifactRecordStore::artifact_for_call`: the newest live row of `ws` with this source call and label (not
    /// deleted, not expired at `now`); the latest `created_at_ms`, then `artifact_id`, wins (spec 16's
    /// `find_by_call`).
    pub(crate) async fn artifact_for_call(
        &self,
        ws: WorkspaceId,
        call: CallId,
        label: &str,
        now: EpochMs,
    ) -> StoreResult<Option<ArtifactRecord>> {
        let st = self.state();
        Ok(st
            .artifacts
            .values()
            .filter(|a| {
                a.workspace_id == ws
                    && a.source_call_id == Some(call)
                    && a.label.as_deref() == Some(label)
                    && a.deleted_at_ms.is_none()
                    && a.expires_at_ms.is_none_or(|e| e > now)
            })
            .max_by_key(|a| (a.created_at_ms, a.artifact_id))
            .cloned())
    }

    /// `ArtifactRecordStore::expired_artifacts`: rows not deleted whose `expires_at_ms <= now`, by expiry (index
    /// `artifacts_expiry`), at most `limit`.
    pub(crate) async fn expired_artifacts(
        &self,
        now: EpochMs,
        limit: u32,
    ) -> StoreResult<Vec<ArtifactRecord>> {
        let st = self.state();
        let mut rows: Vec<ArtifactRecord> = st
            .artifacts
            .values()
            .filter(|a| a.deleted_at_ms.is_none() && a.expires_at_ms.is_some_and(|e| e <= now))
            .cloned()
            .collect();
        rows.sort_by_key(|a| (a.expires_at_ms, a.artifact_id));
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(rows)
    }

    /// `ArtifactRecordStore::mark_artifact_deleted`: sets `deleted_at_ms = now` once; a second call is a no-op.
    pub(crate) async fn mark_artifact_deleted(
        &self,
        id: ArtifactId,
        now: EpochMs,
    ) -> StoreResult<()> {
        let mut st = self.state();
        let row = st
            .artifacts
            .get_mut(&id)
            .ok_or_else(|| not_found("artifact"))?;
        row.deleted_at_ms = row.deleted_at_ms.or(Some(now));
        Ok(())
    }

    /// `ArtifactRecordStore::sha256_referenced`: whether a row that is not deleted names this file.
    pub(crate) async fn sha256_referenced(&self, sha: &Sha256) -> StoreResult<bool> {
        Ok(self
            .state()
            .artifacts
            .values()
            .any(|a| a.sha256 == *sha && a.deleted_at_ms.is_none()))
    }
}

#[cfg(test)]
mod tests;
