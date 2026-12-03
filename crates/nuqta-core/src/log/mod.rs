//! `PointLog`, the durable source of truth of one store (spec 02 §10). The HNSW index is in memory and derived.

mod mem;

pub use mem::{LogOpKind, MemPointLog};

use crate::error::NuqtaError;
use crate::types::{CollectionName, CollectionSpec, EnsureOutcome, Lsn, Point, PointId};

/// One logged operation. Upsert vectors are already in stored f32 form (§6.2).
#[derive(Debug, Clone, PartialEq)]
pub enum PointOp {
    /// Insert or replace a point.
    Upsert(Point),
    /// Remove a point (a no-op for an absent id).
    Delete(PointId),
}

impl PointOp {
    /// The point id the op is about.
    #[must_use]
    pub fn id(&self) -> PointId {
        match self {
            Self::Upsert(p) => p.id,
            Self::Delete(id) => *id,
        }
    }
}

/// An op with its lsn.
#[derive(Debug, Clone, PartialEq)]
pub struct LoggedOp {
    /// The op's lsn.
    pub lsn: Lsn,
    /// The op.
    pub op: PointOp,
}

/// What `append` assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendReceipt {
    /// The collection incarnation the ops were written to.
    pub incarnation: u64,
    /// The first assigned lsn.
    pub first: Lsn,
    /// The last assigned lsn.
    pub last: Lsn,
}

/// A collection as the log records it.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionRecord {
    /// The spec.
    pub spec: CollectionSpec,
    /// Assigned by `create_collection`; strictly increasing per log.
    pub incarnation: u64,
    /// The last assigned lsn (0 when none).
    pub head_lsn: Lsn,
    /// `Lsn(0)` at creation; raised only by `prune_tombstones`.
    pub replay_floor: Lsn,
    /// Creation time.
    pub created_at_ms: i64,
}

/// A stored snapshot's metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMeta {
    /// The lsn the snapshot reflects.
    pub lsn: Lsn,
    /// Blob length in bytes.
    pub len: u64,
    /// SHA-256 of the blob.
    pub sha256: [u8; 32],
    /// Creation time.
    pub created_at_ms: i64,
}

/// Largest `read_since` page.
pub const MAX_READ_LIMIT: u32 = 10_000;

/// The durable log of one store (§10.1). Incarnation and replay-floor rules:
/// - `create_collection` of an absent collection assigns an incarnation strictly greater than any earlier one in
///   the log (dropped collections included) and sets `replay_floor = Lsn(0)`; `Existed` and `SpecMismatch` leave the
///   record unchanged.
/// - `append` and `read_since` check, in this order: collection absent → `CollectionNotFound`; `incarnation` ≠ the
///   record's → `IncarnationChanged(name)`; for `read_since` only, `0 < after < replay_floor` →
///   `ReplayGap { floor }`. A refused call has no effect. These checks run atomically with the write or read.
/// - `prune_tombstones(up_to)` sets `replay_floor := max(replay_floor, up_to)` atomically with the removal.
#[async_trait::async_trait]
pub trait PointLog: Send + Sync + 'static {
    /// Creates the collection (`Created`), or reports `Existed` for an equal spec / `SpecMismatch` otherwise.
    async fn create_collection(
        &self,
        spec: &CollectionSpec,
        created_at_ms: i64,
    ) -> Result<EnsureOutcome, NuqtaError>;
    /// The collection's record.
    async fn get_collection(
        &self,
        name: &CollectionName,
    ) -> Result<Option<CollectionRecord>, NuqtaError>;
    /// Every record, sorted by name.
    async fn list_collections(&self) -> Result<Vec<CollectionRecord>, NuqtaError>;
    /// Drops the collection with its points and snapshots; `true` if it existed.
    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError>;

    /// Atomic: all ops or none. Ops get consecutive lsns head+1..=head+n. Ids unique within ops, else
    /// `DuplicateId` and nothing is written. Empty ops → `InvalidQuery("empty append")`. `incarnation` ≠ the
    /// collection's current one → `IncarnationChanged`, nothing written.
    async fn append(
        &self,
        c: &CollectionName,
        incarnation: u64,
        ops: &[PointOp],
    ) -> Result<AppendReceipt, NuqtaError>;
    /// Ops with lsn > `after`, ascending lsn, at most `limit` (1..=10_000). Collapsed: only the latest op per point
    /// is guaranteed to be present. `incarnation` ≠ current → `IncarnationChanged`; `0 < after < replay_floor` →
    /// `ReplayGap { floor }`.
    async fn read_since(
        &self,
        c: &CollectionName,
        incarnation: u64,
        after: Lsn,
        limit: u32,
    ) -> Result<Vec<LoggedOp>, NuqtaError>;
    /// The collection's head lsn.
    async fn head_lsn(&self, c: &CollectionName) -> Result<Lsn, NuqtaError>;

    /// Stores a snapshot (`meta.lsn ≤ head`, `meta.len == blob.len()`, `meta.sha256 == SHA-256(blob)`), replacing
    /// one with the same lsn.
    async fn put_snapshot(
        &self,
        c: &CollectionName,
        meta: &SnapshotMeta,
        blob: &[u8],
    ) -> Result<(), NuqtaError>;
    /// Snapshot metadata, descending lsn.
    async fn list_snapshots(&self, c: &CollectionName) -> Result<Vec<SnapshotMeta>, NuqtaError>;
    /// The exact bytes of the snapshot at `lsn`.
    async fn read_snapshot(
        &self,
        c: &CollectionName,
        lsn: Lsn,
    ) -> Result<Option<Vec<u8>>, NuqtaError>;
    /// Deletes snapshots with lsn < `lsn`; returns how many.
    async fn delete_snapshots_before(
        &self,
        c: &CollectionName,
        lsn: Lsn,
    ) -> Result<u64, NuqtaError>;
    /// Physically removes Delete records with lsn ≤ `up_to` and sets `replay_floor := max(replay_floor, up_to)`,
    /// both atomically. Returns how many records were removed.
    async fn prune_tombstones(&self, c: &CollectionName, up_to: Lsn) -> Result<u64, NuqtaError>;
}
