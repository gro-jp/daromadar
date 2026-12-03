//! The `HnswStore` cases HS-foreign-prune, HS-foreign-delete and HS-recreate (spec 02 §21; feature `testkit`,
//! dev edges only): two stores on ONE shared log.
//!
//! ```text
//! nuqta_hnsw::assert_hnsw_store_contract!(hs_mem, async {
//!     let log = MemPointLog::new();
//!     move || log.clone()
//! });
//! ```
//!
//! The factory expression yields a closure that opens a new `L` handle on the shared underlying log (a
//! `MemPointLog` clone, `PgPointLog::new(pool.clone())`, `RedbPointLog::new(db.clone())`).

/// The HS cases, one `pub async fn` each.
pub mod hnsw_store {
    use std::sync::Arc;

    use nuqta_core::{
        Clock, CollectionName, CollectionSpec, EnsureOutcome, HnswParams, IndexKind, Metric,
        NuqtaError, Payload, Point, PointId, PointLog, Query, ReadOptions, Vector, VectorStore,
    };

    use crate::{HnswStore, HnswStoreConfig};

    /// A clock fixed at one instant.
    #[derive(Debug, Clone, Copy)]
    pub struct FixedClock(pub i64);

    impl Clock for FixedClock {
        fn now_ms(&self) -> i64 {
            self.0
        }
    }

    /// Opens a store with the default config on `log`.
    ///
    /// # Panics
    ///
    /// When `open` fails.
    pub async fn open<L: PointLog>(log: L) -> HnswStore<L> {
        match HnswStore::open(
            log,
            Arc::new(FixedClock(1_767_225_600_000)),
            HnswStoreConfig::default(),
        )
        .await
        {
            Ok((s, _)) => s,
            Err(e) => panic!("open: {e:?}"),
        }
    }

    fn spec(case: &str, dimension: u32) -> CollectionSpec {
        let name =
            CollectionName::parse(&format!("contract-{case}-0")).unwrap_or_else(|e| panic!("{e}"));
        let params = HnswParams {
            m: 4,
            ef_construction: 8,
            ..HnswParams::default()
        };
        CollectionSpec::new(name, dimension, Metric::Dot, IndexKind::Hnsw(params))
    }

    fn pt(n: u128, v: &[f32]) -> Point {
        Point {
            id: PointId::from_u128(n),
            vector: Vector(v.to_vec()),
            payload: Payload::new(),
        }
    }

    #[track_caller]
    fn ok<T, E: std::fmt::Debug>(r: Result<T, E>, what: &str) -> T {
        r.unwrap_or_else(|e| panic!("{what}: {e:?}"))
    }

    /// HS-foreign-prune: A applies P; B deletes P, snapshots twice and prunes; `A.refresh()` → P is absent from
    /// get, count and query.
    pub async fn hs_foreign_prune<L: PointLog, F: Fn() -> L>(new_log: &F) {
        let s = spec("hs-foreign-prune", 2);
        let c = &s.name;
        let a = open(new_log()).await;
        assert_eq!(
            ok(a.ensure_collection(s.clone()).await, "ensure"),
            EnsureOutcome::Created
        );
        ok(a.upsert(c, vec![pt(1, &[1.0, 0.0])]).await, "A upsert P");
        let b = open(new_log()).await;
        assert_eq!(ok(b.count(c, None).await, "B sees P"), 1);
        assert_eq!(
            ok(b.delete(c, &[PointId::from_u128(1)]).await, "B delete P"),
            1
        );
        ok(b.upsert(c, vec![pt(2, &[0.0, 1.0])]).await, "B upsert Q");
        ok(b.snapshot(c).await, "B snapshot 1");
        ok(b.upsert(c, vec![pt(3, &[0.5, 0.5])]).await, "B upsert R");
        ok(b.snapshot(c).await, "B snapshot 2");
        let rec = ok(b.log().get_collection(c).await, "record").unwrap_or_else(|| panic!("record"));
        assert!(
            rec.replay_floor.0 >= 2,
            "the delete of P is pruned (floor {:?})",
            rec.replay_floor
        );
        ok(a.refresh(c).await, "A refresh");
        assert_eq!(
            ok(
                a.get(c, &[PointId::from_u128(1)], ReadOptions::ALL).await,
                "get"
            ),
            vec![None]
        );
        assert_eq!(ok(a.count(c, None).await, "count"), 2);
        let r = ok(a.query(c, Query::new(vec![1.0, 0.0], 10)).await, "query");
        assert!(r.iter().all(|p| p.id != PointId::from_u128(1)));
        assert_eq!(r.len(), 2);
    }

    /// HS-foreign-delete: B inserts X; A (not refreshed) deletes X and counts 1; X is absent from A, from B after
    /// refresh, and from a reopened store.
    pub async fn hs_foreign_delete<L: PointLog, F: Fn() -> L>(new_log: &F) {
        let s = spec("hs-foreign-delete", 2);
        let c = &s.name;
        let x = PointId::from_u128(7);
        let a = open(new_log()).await;
        ok(a.ensure_collection(s.clone()).await, "ensure");
        let b = open(new_log()).await;
        ok(
            b.upsert(c, vec![pt(7, &[1.0, 2.0]), pt(8, &[2.0, 1.0])])
                .await,
            "B upsert X",
        );
        assert_eq!(ok(a.delete(c, &[x]).await, "A delete X"), 1);
        assert_eq!(
            ok(a.get(c, &[x], ReadOptions::NONE).await, "A get"),
            vec![None]
        );
        assert_eq!(ok(a.count(c, None).await, "A count"), 1);
        ok(b.refresh(c).await, "B refresh");
        assert_eq!(
            ok(b.get(c, &[x], ReadOptions::NONE).await, "B get"),
            vec![None]
        );
        let reopened = open(new_log()).await;
        assert_eq!(
            ok(
                reopened.get(c, &[x], ReadOptions::NONE).await,
                "reopened get"
            ),
            vec![None]
        );
        assert_eq!(ok(reopened.count(c, None).await, "reopened count"), 1);
    }

    /// HS-recreate: A at applied_lsn 500; B drops, recreates with a different dimension and writes exactly 500 ops;
    /// `A.upsert` reloads and returns `SpecMismatch`, and A never holds old-incarnation points.
    pub async fn hs_recreate<L: PointLog, F: Fn() -> L>(new_log: &F) {
        let s = spec("hs-recreate", 2);
        let c = &s.name;
        let a = open(new_log()).await;
        ok(a.ensure_collection(s.clone()).await, "ensure");
        for b in 0..5u128 {
            let pts = (0..100u128)
                .map(|i| pt(b * 100 + i, &[1.0, f32::from(u8::try_from(i).unwrap_or(0))]))
                .collect();
            ok(a.upsert(c, pts).await, "A upsert");
        }
        let b = open(new_log()).await;
        assert!(ok(b.drop_collection(c).await, "B drop"));
        let s3 = spec("hs-recreate", 3);
        assert_eq!(
            ok(b.ensure_collection(s3.clone()).await, "B recreate"),
            EnsureOutcome::Created
        );
        for k in 0..5u128 {
            let pts = (0..100u128)
                .map(|i| {
                    pt(
                        10_000 + k * 100 + i,
                        &[1.0, 0.0, f32::from(u8::try_from(i).unwrap_or(0))],
                    )
                })
                .collect();
            ok(b.upsert(c, pts).await, "B upsert");
        }
        assert_eq!(ok(b.log().head_lsn(c).await, "head").0, 500);
        match a.upsert(c, vec![pt(1, &[1.0, 1.0])]).await {
            Err(NuqtaError::SpecMismatch(_)) => {}
            other => panic!("expected SpecMismatch, got {other:?}"),
        }
        assert_eq!(ok(a.collection(c).await, "A spec"), Some(s3));
        let old: Vec<PointId> = (0..500u128).step_by(37).map(PointId::from_u128).collect();
        assert!(
            ok(a.get(c, &old, ReadOptions::NONE).await, "A get old")
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(ok(a.count(c, None).await, "A count"), 500);
    }

    /// HS-recreate, drop without recreate: `A.upsert` returns `CollectionNotFound` and A forgets the collection.
    pub async fn hs_recreate_dropped<L: PointLog, F: Fn() -> L>(new_log: &F) {
        let s = spec("hs-recreate-dropped", 2);
        let c = &s.name;
        let a = open(new_log()).await;
        ok(a.ensure_collection(s.clone()).await, "ensure");
        ok(a.upsert(c, vec![pt(1, &[1.0, 0.0])]).await, "A upsert");
        let b = open(new_log()).await;
        assert!(ok(b.drop_collection(c).await, "B drop"));
        match a.upsert(c, vec![pt(2, &[1.0, 1.0])]).await {
            Err(NuqtaError::CollectionNotFound(_)) => {}
            other => panic!("expected CollectionNotFound, got {other:?}"),
        }
        assert_eq!(ok(a.collection(c).await, "A spec"), None);
        match a.count(c, None).await {
            Err(NuqtaError::CollectionNotFound(_)) => {}
            other => panic!("expected CollectionNotFound, got {other:?}"),
        }
    }
}

/// Generates one `#[tokio::test]` per HS case in a module `$name`. `$make` is an expression evaluated and awaited
/// once per case that yields a closure `Fn() -> L` opening a new handle on one shared log.
#[macro_export]
macro_rules! assert_hnsw_store_contract {
    ($name:ident, $make:expr) => {
        #[allow(unused_imports)]
        mod $name {
            use super::*;

            #[tokio::test]
            async fn hs_foreign_prune() {
                let f = $make.await;
                $crate::contract::hnsw_store::hs_foreign_prune(&f).await;
            }
            #[tokio::test]
            async fn hs_foreign_delete() {
                let f = $make.await;
                $crate::contract::hnsw_store::hs_foreign_delete(&f).await;
            }
            #[tokio::test]
            async fn hs_recreate() {
                let f = $make.await;
                $crate::contract::hnsw_store::hs_recreate(&f).await;
            }
            #[tokio::test]
            async fn hs_recreate_dropped() {
                let f = $make.await;
                $crate::contract::hnsw_store::hs_recreate_dropped(&f).await;
            }
        }
    };
}
