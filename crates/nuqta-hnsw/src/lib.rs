//! nuqta's own HNSW approximate nearest-neighbour index over any PointLog.
//!
//! [`HnswStore<L: PointLog>`](HnswStore) implements `nuqta_core::VectorStore` (spec 02 §11–§16): an in-memory index
//! per collection (slots, tombstones, f32/f16/int8 vectors, a seeded HNSW graph, key-index postings), a filter
//! planner with exact fallbacks (§13), single-writer apply in log order (§14), compaction in three phases, versioned
//! checksummed snapshots (§15) and open/recovery from snapshot plus log replay (§16). The graph is deterministic: the
//! same spec, op sequence and build give identical snapshot bytes (§12.6). No I/O of its own; durability is the
//! `PointLog`'s.
#![forbid(unsafe_code)]

mod arena;
mod config;
#[cfg(any(test, feature = "testkit"))]
pub mod contract;
mod graph;
mod index;
mod snapshot;
mod store;

pub use config::{CompactionConfig, HnswStoreConfig, PlannerConfig, PlannerMode, SnapshotConfig};
pub use index::{ExactReason, Fallback, LayerMode, PlanPath, PlanTrace};
pub use snapshot::{FORMAT as SNAPSHOT_FORMAT, MAGIC as SNAPSHOT_MAGIC};
pub use store::{
    BuiltIndex, CollectionOpen, CompactionJob, CompactionReport, HnswStore, MaintenanceStatus,
    OpenReport, OpenSource,
};

#[cfg(test)]
mod contract_runs {
    use std::sync::Arc;

    use nuqta_core::MemPointLog;
    use nuqta_core::contract::VectorStoreCaps;

    use crate::contract::hnsw_store::FixedClock;
    use crate::{HnswStore, HnswStoreConfig};

    async fn open_mem() -> HnswStore<MemPointLog> {
        match HnswStore::open(
            MemPointLog::new(),
            Arc::new(FixedClock(0)),
            HnswStoreConfig::default(),
        )
        .await
        {
            Ok((s, _)) => s,
            Err(e) => panic!("open: {e:?}"),
        }
    }

    nuqta_core::assert_vector_store_contract!(hnsw_index, open_mem(), VectorStoreCaps::FULL);
    nuqta_core::assert_vector_store_contract!(
        exact_index,
        open_mem(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Exact
    );
    crate::assert_hnsw_store_contract!(hs_mem, async {
        let log = MemPointLog::new();
        move || log.clone()
    });
}
