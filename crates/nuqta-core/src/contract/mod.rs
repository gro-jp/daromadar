//! Contract cases every backend runs (spec 02 §21; feature `testkit`, dev edges only).
//!
//! [`vector_store`] holds the VS cases and [`point_log`] the PL cases, one `pub async fn` each. The macros
//! [`assert_vector_store_contract!`](crate::assert_vector_store_contract) and
//! [`assert_point_log_contract!`](crate::assert_point_log_contract) expand to a module of `#[tokio::test]` functions
//! (the calling crate needs `tokio` with `macros` and `rt` as a dev-dependency):
//!
//! ```text
//! nuqta_core::assert_vector_store_contract!(exact, async { ExactStore::new() }, VectorStoreCaps::FULL);
//! nuqta_core::assert_vector_store_contract!(hnsw_exact_index, async { open().await }, VectorStoreCaps::FULL,
//!     IndexKind::Exact);
//! nuqta_core::assert_point_log_contract!(mem, async { MemPointLog::new() });
//! ```
//!
//! The optional fourth argument of the vector-store macro is the `IndexKind` the cases put into their specs
//! (default `Hnsw(HnswParams::default())`), so a backend runs the contract once per index kind. Each case creates
//! its own uniquely named collections (`contract-<case>-<n>`), so cases may run concurrently against one backend.

pub mod point_log;
pub mod vector_store;

use crate::types::{
    CollectionName, CollectionSpec, IndexKind, Metric, Payload, PayloadValue, Point, PointId,
    Quantization, Vector,
};

/// What a backend supports where backends differ (§19.4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VectorStoreCaps {
    /// `Prefix` filters work.
    pub prefix_filter: bool,
    /// `IsNull` and `HasKey` follow §7.2 exactly for `Null` values and empty lists.
    pub null_and_has_key_exact: bool,
    /// The set returned at a k-boundary among equal scores is cut by ascending id.
    pub tie_cut_by_id: bool,
    /// `scroll` pages by ascending id.
    pub scroll_by_id: bool,
    /// Allowed absolute score difference from hand-computed values.
    pub score_tolerance: f32,
}

impl VectorStoreCaps {
    /// Every capability, tolerance 1e-5.
    pub const FULL: Self = Self {
        prefix_filter: true,
        null_and_has_key_exact: true,
        tie_cut_by_id: true,
        scroll_by_id: true,
        score_tolerance: 1e-5,
    };
    /// Qdrant's parity limits (§19.4); `scroll_by_id` stays off until its probe confirms the order.
    pub const QDRANT: Self = Self {
        prefix_filter: false,
        null_and_has_key_exact: false,
        tie_cut_by_id: false,
        scroll_by_id: false,
        score_tolerance: 1e-4,
    };
}

/// The configuration a contract run passes to every case.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ctx {
    /// Backend capabilities.
    pub caps: VectorStoreCaps,
    /// The index kind the cases' specs use.
    pub index: IndexKind,
}

impl Ctx {
    /// A spec for collection `contract-<case>-<n>`.
    #[must_use]
    pub fn spec(&self, case: &str, n: u32, dimension: u32, metric: Metric) -> CollectionSpec {
        CollectionSpec {
            quantization: Quantization::F32,
            ..CollectionSpec::new(coll_name(case, n), dimension, metric, self.index)
        }
    }
}

/// `contract-<case>-<n>`.
///
/// # Panics
///
/// If `case` makes an invalid name (cases use lowercase names).
#[must_use]
pub fn coll_name(case: &str, n: u32) -> CollectionName {
    match CollectionName::parse(&format!("contract-{case}-{n}")) {
        Ok(c) => c,
        Err(e) => panic!("contract collection name: {e}"),
    }
}

/// `PointId::from_u128(n)`.
#[must_use]
pub fn pid(n: u128) -> PointId {
    PointId::from_u128(n)
}

/// A point with the given vector and payload.
#[must_use]
pub fn point(n: u128, v: &[f32], payload: Payload) -> Point {
    Point {
        id: pid(n),
        vector: Vector(v.to_vec()),
        payload,
    }
}

/// A payload from pairs.
#[must_use]
pub fn payload(entries: &[(&str, PayloadValue)]) -> Payload {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

/// Unwraps a contract step, naming it on failure.
///
/// # Panics
///
/// When `r` is an error.
#[track_caller]
pub fn ok<T, E: std::fmt::Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

/// Generates one `#[tokio::test]` per vector-store case (spec 02 §21) in a module `$name`.
///
/// `$make` is an expression evaluated and awaited once per case that yields a fresh store; `$caps` a
/// [`VectorStoreCaps`]; the optional `$index` the `IndexKind` the cases' specs use.
#[macro_export]
macro_rules! assert_vector_store_contract {
    ($name:ident, $make:expr, $caps:expr) => {
        $crate::assert_vector_store_contract!(
            $name,
            $make,
            $caps,
            $crate::IndexKind::Hnsw($crate::HnswParams::default())
        );
    };
    ($name:ident, $make:expr, $caps:expr, $index:expr) => {
        #[allow(unused_imports)]
        mod $name {
            use super::*;

            fn __ctx() -> $crate::contract::Ctx {
                $crate::contract::Ctx {
                    caps: $caps,
                    index: $index,
                }
            }

            $crate::__nuqta_vs_case!(
                $make,
                vs01_ensure,
                vs02_invalid_specs,
                vs03_missing_collection,
                vs04_drop_and_recreate,
                vs05_roundtrip_per_metric_and_quantization,
                vs06_overwrite_replaces,
                vs07_invalid_vectors_reject_batch,
                vs08_batch_rules,
                vs09_invalid_payloads,
                vs10_delete_counts,
                vs11_empty_collection,
                vs12_score_convention,
                vs13_cosine_scaling,
                vs14_ties_by_id,
                vs15_k_threshold_and_read_flags,
                vs16_filter_truth_table,
                vs17_boolean_filters,
                vs18_invalid_filters_and_queries,
                vs19_scroll_pagination,
                vs20_get_alignment,
                vs21_concurrency
            );

            #[tokio::test]
            async fn vs22_differential_a() {
                let s = $make.await;
                $crate::contract::vector_store::vs22_differential(&s, &__ctx(), 0..50).await;
            }
            #[tokio::test]
            async fn vs22_differential_b() {
                let s = $make.await;
                $crate::contract::vector_store::vs22_differential(&s, &__ctx(), 50..100).await;
            }
            #[tokio::test]
            async fn vs22_differential_c() {
                let s = $make.await;
                $crate::contract::vector_store::vs22_differential(&s, &__ctx(), 100..150).await;
            }
            #[tokio::test]
            async fn vs22_differential_d() {
                let s = $make.await;
                $crate::contract::vector_store::vs22_differential(&s, &__ctx(), 150..200).await;
            }
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __nuqta_vs_case {
    ($make:expr, $($case:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $case() {
                let s = $make.await;
                $crate::contract::vector_store::$case(&s, &__ctx()).await;
            }
        )+
    };
}

/// Generates one `#[tokio::test]` per point-log case (PL01–PL10, spec 02 §21) in a module `$name`. `$make` yields
/// a fresh log per case; PL10 clones it to get a second handle on the same log.
#[macro_export]
macro_rules! assert_point_log_contract {
    ($name:ident, $make:expr) => {
        #[allow(unused_imports)]
        mod $name {
            use super::*;

            $crate::__nuqta_pl_case!(
                $make,
                pl01_create_get_list,
                pl02_append_lsns,
                pl03_append_rejections,
                pl04_read_since_paging,
                pl05_replay_property,
                pl05_replay_property_after_prune,
                pl06_bit_exact_roundtrip,
                pl07_drop_and_recreate,
                pl08_snapshots,
                pl08_snapshots_multi_chunk,
                pl09_prune_and_floor
            );

            #[tokio::test]
            async fn pl10_concurrent_handles() {
                let log = $make.await;
                $crate::contract::point_log::pl10_concurrent_handles(&log).await;
            }
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __nuqta_pl_case {
    ($make:expr, $($case:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $case() {
                let log = $make.await;
                $crate::contract::point_log::$case(&log).await;
            }
        )+
    };
}
