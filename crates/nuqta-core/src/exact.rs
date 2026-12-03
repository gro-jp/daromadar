//! `ExactStore` (spec 02 §5.4): the in-memory correctness oracle. It ignores `index` and `quantization` (always
//! f32, always a full scan with the §8 kernels), keeps points in a `BTreeMap<PointId, (Vector, Payload)>` per
//! collection and uses the shared filter evaluation. Not durable.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::error::NuqtaError;
use crate::filter::{Filter, matches, validate_filter};
use crate::score::{finish_results, score};
use crate::store::VectorStore;
use crate::types::{
    CollectionName, CollectionSpec, EnsureOutcome, Payload, Point, PointId, PointRecord, Query,
    ReadOptions, ScoredPoint, ScrollPage, Vector,
};
use crate::validate::{self, MAX_BATCH};

#[derive(Debug)]
struct ExactCollection {
    spec: CollectionSpec,
    points: BTreeMap<PointId, (Vector, Payload)>,
}

type Colls = BTreeMap<CollectionName, ExactCollection>;

/// The exact, in-memory reference `VectorStore`.
#[derive(Debug, Default)]
pub struct ExactStore {
    colls: RwLock<Colls>,
}

fn not_found(c: &CollectionName) -> NuqtaError {
    NuqtaError::CollectionNotFound(c.to_string())
}

fn record(id: PointId, v: &Vector, p: &Payload, read: ReadOptions) -> PointRecord {
    PointRecord {
        id,
        payload: read.with_payload.then(|| p.clone()),
        vector: read.with_vector.then(|| v.clone()),
    }
}

fn filter_ok(f: Option<&Filter>) -> Result<(), NuqtaError> {
    f.map_or(Ok(()), validate_filter)
}

impl ExactStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> Result<RwLockReadGuard<'_, Colls>, NuqtaError> {
        self.colls.read().map_err(|_| NuqtaError::Poisoned)
    }

    fn write(&self) -> Result<RwLockWriteGuard<'_, Colls>, NuqtaError> {
        self.colls.write().map_err(|_| NuqtaError::Poisoned)
    }
}

#[async_trait::async_trait]
impl VectorStore for ExactStore {
    async fn ensure_collection(&self, spec: CollectionSpec) -> Result<EnsureOutcome, NuqtaError> {
        let spec = validate::spec(spec)?;
        let mut colls = self.write()?;
        if let Some(c) = colls.get(&spec.name) {
            return if c.spec == spec {
                Ok(EnsureOutcome::Existed)
            } else {
                Err(NuqtaError::SpecMismatch(spec.name.to_string()))
            };
        }
        colls.insert(
            spec.name.clone(),
            ExactCollection {
                spec,
                points: BTreeMap::new(),
            },
        );
        Ok(EnsureOutcome::Created)
    }

    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError> {
        Ok(self.write()?.remove(name).is_some())
    }

    async fn collection(
        &self,
        name: &CollectionName,
    ) -> Result<Option<CollectionSpec>, NuqtaError> {
        Ok(self.read()?.get(name).map(|c| c.spec.clone()))
    }

    async fn list_collections(&self) -> Result<Vec<CollectionSpec>, NuqtaError> {
        Ok(self.read()?.values().map(|c| c.spec.clone()).collect())
    }

    async fn upsert(&self, c: &CollectionName, points: Vec<Point>) -> Result<(), NuqtaError> {
        let mut colls = self.write()?;
        let coll = colls.get_mut(c).ok_or_else(|| not_found(c))?;
        let points = validate::points(&coll.spec, points, MAX_BATCH)?;
        for p in points {
            coll.points.insert(p.id, (p.vector, p.payload));
        }
        Ok(())
    }

    async fn delete(&self, c: &CollectionName, ids: &[PointId]) -> Result<u64, NuqtaError> {
        let mut colls = self.write()?;
        let coll = colls.get_mut(c).ok_or_else(|| not_found(c))?;
        validate::ids(ids, MAX_BATCH)?;
        let distinct: BTreeSet<&PointId> = ids.iter().collect();
        let mut removed = 0u64;
        for id in distinct {
            if coll.points.remove(id).is_some() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    async fn get(
        &self,
        c: &CollectionName,
        ids: &[PointId],
        read: ReadOptions,
    ) -> Result<Vec<Option<PointRecord>>, NuqtaError> {
        let colls = self.read()?;
        let coll = colls.get(c).ok_or_else(|| not_found(c))?;
        validate::ids(ids, MAX_BATCH)?;
        Ok(ids
            .iter()
            .map(|id| coll.points.get(id).map(|(v, p)| record(*id, v, p, read)))
            .collect())
    }

    async fn query(&self, c: &CollectionName, q: Query) -> Result<Vec<ScoredPoint>, NuqtaError> {
        let colls = self.read()?;
        let coll = colls.get(c).ok_or_else(|| not_found(c))?;
        let q = validate::query(&coll.spec, q)?;
        let metric = coll.spec.metric;
        let mut out: Vec<ScoredPoint> = coll
            .points
            .iter()
            .filter(|(id, (_, p))| q.filter.as_ref().is_none_or(|f| matches(f, p, id)))
            .map(|(id, (v, p))| ScoredPoint {
                id: *id,
                score: score(metric, &q.vector.0, &v.0),
                payload: q.read.with_payload.then(|| p.clone()),
                vector: q.read.with_vector.then(|| v.clone()),
            })
            .collect();
        finish_results(
            &mut out,
            usize::try_from(q.k).unwrap_or(usize::MAX),
            q.score_threshold,
        );
        Ok(out)
    }

    async fn count(&self, c: &CollectionName, filter: Option<&Filter>) -> Result<u64, NuqtaError> {
        let colls = self.read()?;
        let coll = colls.get(c).ok_or_else(|| not_found(c))?;
        filter_ok(filter)?;
        let n = coll
            .points
            .iter()
            .filter(|(id, (_, p))| filter.is_none_or(|f| matches(f, p, id)))
            .count();
        Ok(u64::try_from(n).unwrap_or(u64::MAX))
    }

    async fn scroll(
        &self,
        c: &CollectionName,
        filter: Option<&Filter>,
        after: Option<PointId>,
        limit: u32,
        read: ReadOptions,
    ) -> Result<ScrollPage, NuqtaError> {
        let colls = self.read()?;
        let coll = colls.get(c).ok_or_else(|| not_found(c))?;
        validate::scroll_limit(limit)?;
        filter_ok(filter)?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let range = match after {
            Some(a) => coll
                .points
                .range((std::ops::Bound::Excluded(a), std::ops::Bound::Unbounded)),
            None => coll.points.range(..),
        };
        let mut points: Vec<PointRecord> = range
            .filter(|(id, (_, p))| filter.is_none_or(|f| matches(f, p, id)))
            .take(limit + 1)
            .map(|(id, (v, p))| record(*id, v, p, read))
            .collect();
        let more = points.len() > limit;
        points.truncate(limit);
        let next = if more {
            points.last().map(|p| p.id)
        } else {
            None
        };
        Ok(ScrollPage { points, next })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{IndexKind, Metric};

    crate::assert_vector_store_contract!(
        exact_contract,
        async { ExactStore::new() },
        crate::contract::VectorStoreCaps::FULL
    );

    #[tokio::test]
    async fn poisoned_lock_reports_poisoned() {
        let s = ExactStore::new();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = s.colls.write().unwrap();
            panic!("poison");
        }));
        let name = CollectionName::parse("c").unwrap();
        assert!(matches!(
            s.collection(&name).await,
            Err(NuqtaError::Poisoned)
        ));
        let spec = CollectionSpec::new(name, 2, Metric::Dot, IndexKind::Exact);
        assert!(matches!(
            s.ensure_collection(spec).await,
            Err(NuqtaError::Poisoned)
        ));
    }
}
