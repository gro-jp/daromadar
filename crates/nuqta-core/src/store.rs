//! The `VectorStore` trait (spec 02 §5). `async_trait` for object safety: `daromadar-memory` holds
//! `Arc<dyn VectorStore>`.

use crate::error::NuqtaError;
use crate::filter::Filter;
use crate::types::{
    CollectionName, CollectionSpec, EnsureOutcome, Point, PointId, PointRecord, Query, ReadOptions,
    ScoredPoint, ScrollPage,
};

/// A vector store. Method semantics are spec 02 §5.1; visibility and concurrency §5.2; determinism §5.3.
/// Calls on a missing collection return `CollectionNotFound`, except `drop_collection` and `collection`.
#[async_trait::async_trait]
pub trait VectorStore: Send + Sync + 'static {
    /// Absent → create empty (`Created`); present with an equal spec → `Existed`; any difference →
    /// `SpecMismatch`. Never alters an existing collection.
    async fn ensure_collection(&self, spec: CollectionSpec) -> Result<EnsureOutcome, NuqtaError>;
    /// Removes the collection, its points and snapshots; `true` if it existed.
    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError>;
    /// The collection's spec, if it exists.
    async fn collection(&self, name: &CollectionName)
    -> Result<Option<CollectionSpec>, NuqtaError>;
    /// Every collection's spec, sorted by name.
    async fn list_collections(&self) -> Result<Vec<CollectionSpec>, NuqtaError>;

    /// Inserts or replaces whole points (no payload merge).
    async fn upsert(&self, c: &CollectionName, points: Vec<Point>) -> Result<(), NuqtaError>;
    /// Removes existing ids; returns how many existed and were removed.
    async fn delete(&self, c: &CollectionName, ids: &[PointId]) -> Result<u64, NuqtaError>;
    /// One entry per input id, in input order; `None` for missing.
    async fn get(
        &self,
        c: &CollectionName,
        ids: &[PointId],
        read: ReadOptions,
    ) -> Result<Vec<Option<PointRecord>>, NuqtaError>;
    /// At most `k` results sorted by (score desc, id asc), after the filter and then the threshold.
    async fn query(&self, c: &CollectionName, q: Query) -> Result<Vec<ScoredPoint>, NuqtaError>;
    /// Exact number of live points matching `filter`.
    async fn count(&self, c: &CollectionName, filter: Option<&Filter>) -> Result<u64, NuqtaError>;
    /// Live points matching `filter` with id > `after`, ascending, at most `limit`.
    async fn scroll(
        &self,
        c: &CollectionName,
        filter: Option<&Filter>,
        after: Option<PointId>,
        limit: u32,
        read: ReadOptions,
    ) -> Result<ScrollPage, NuqtaError>;
}
