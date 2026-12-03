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
    use crate::{HnswStore, HnswStoreConfig, PlannerConfig};

    async fn open_with(config: HnswStoreConfig) -> HnswStore<MemPointLog> {
        match HnswStore::open(MemPointLog::new(), Arc::new(FixedClock(0)), config).await {
            Ok((s, _)) => s,
            Err(e) => panic!("open: {e:?}"),
        }
    }

    async fn open_mem() -> HnswStore<MemPointLog> {
        open_with(HnswStoreConfig::default()).await
    }

    /// The contract fixtures hold at most a few hundred points, so with the default planner every query of an Hnsw
    /// collection takes §13 step 2's small-allowed exact scan. This configuration turns that rule and the ratio
    /// rule off (mode `Auto` keeps its fallbacks), so the graph search itself answers the contract.
    async fn open_graph_planner() -> HnswStore<MemPointLog> {
        open_with(HnswStoreConfig {
            planner: PlannerConfig {
                exact_max_allowed: 0,
                exact_max_ratio: 0.0,
                ..PlannerConfig::default()
            },
            ..HnswStoreConfig::default()
        })
        .await
    }

    // The run matrix of spec 02 §21 and §Tests: Hnsw and Exact index kinds × {F32, F16, Int8 with rescoring, Int8
    // without}. The F32 Hnsw contract runs with both planners; the quantized Hnsw runs use the graph planner.
    nuqta_core::assert_vector_store_contract!(hnsw_index, open_mem(), VectorStoreCaps::FULL);
    nuqta_core::assert_vector_store_contract!(
        hnsw_index_graph_planner,
        open_graph_planner(),
        VectorStoreCaps::FULL
    );
    nuqta_core::assert_vector_store_contract!(
        exact_index,
        open_mem(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Exact
    );
    nuqta_core::assert_vector_store_contract!(
        hnsw_index_f16,
        open_graph_planner(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Hnsw(nuqta_core::HnswParams::default()),
        nuqta_core::Quantization::F16
    );
    nuqta_core::assert_vector_store_contract!(
        hnsw_index_int8_rescore,
        open_graph_planner(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Hnsw(nuqta_core::HnswParams::default()),
        nuqta_core::Quantization::Int8 {
            rescore: true,
            oversampling: 2.0
        }
    );
    nuqta_core::assert_vector_store_contract!(
        hnsw_index_int8,
        open_graph_planner(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Hnsw(nuqta_core::HnswParams::default()),
        nuqta_core::Quantization::Int8 {
            rescore: false,
            oversampling: 2.0
        }
    );
    nuqta_core::assert_vector_store_contract!(
        exact_index_f16,
        open_mem(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Exact,
        nuqta_core::Quantization::F16
    );
    nuqta_core::assert_vector_store_contract!(
        exact_index_int8_rescore,
        open_mem(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Exact,
        nuqta_core::Quantization::Int8 {
            rescore: true,
            oversampling: 2.0
        }
    );
    nuqta_core::assert_vector_store_contract!(
        exact_index_int8,
        open_mem(),
        VectorStoreCaps::FULL,
        nuqta_core::IndexKind::Exact,
        nuqta_core::Quantization::Int8 {
            rescore: false,
            oversampling: 2.0
        }
    );
    crate::assert_hnsw_store_contract!(hs_mem, async {
        let log = MemPointLog::new();
        move || log.clone()
    });
}
