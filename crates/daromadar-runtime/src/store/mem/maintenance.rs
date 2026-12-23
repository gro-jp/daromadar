//! Spec 13's M2 `MaintenanceStore` methods on [`MemControlStore`] (spec 13 §2, §3.2, §12 "By milestone"): the store
//! clock and the migration rows. The other maintenance methods form `HousekeepingStore`, from M4.
//!
//! The mem store applies no migration: `MemState::migrations` holds the rows a test puts there, and
//! `schema_status` returns them by version.

use daromadar_types::EpochMs;

use super::MemControlStore;
use crate::store::{SchemaStatusRow, StoreResult};

#[allow(
    dead_code,
    reason = "inherent `MaintenanceStore` methods; the trait impl that calls them lands with P13' (module docs)"
)]
impl MemControlStore {
    /// `MaintenanceStore::db_now_ms`: the injected clock, which is the mem store's store clock (spec 13 §2).
    pub(crate) async fn db_now_ms(&self) -> StoreResult<EpochMs> {
        Ok(self.store_now_ms())
    }

    /// `MaintenanceStore::schema_status`: the rows of `_migrations`, by version.
    pub(crate) async fn schema_status(&self) -> StoreResult<Vec<SchemaStatusRow>> {
        Ok(self.state().migrations.values().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use daromadar_providers::MemProviderStateStore;
    use daromadar_types::control_mac::FakeControlMacKey;
    use daromadar_types::{SeededIdGen, SimulatedClock};

    use super::*;
    use crate::store::contract::CONTRACT_MAC_KEY;

    fn row(version: i32) -> SchemaStatusRow {
        SchemaStatusRow {
            version,
            name: format!("{version:04}_m"),
            checksum: [u8::try_from(version).unwrap(); 32],
            applied_at_ms: 5,
            execution_ms: 1,
            binary_version: "0.0.0".into(),
        }
    }

    #[tokio::test]
    async fn db_now_follows_the_store_clock_and_status_lists_by_version() {
        let clock = Arc::new(SimulatedClock::new(1_000));
        let store = MemControlStore::new(
            clock.clone(),
            Arc::new(SeededIdGen::new(0)),
            Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY)),
            Arc::new(MemProviderStateStore::new()),
        );
        assert_eq!(store.db_now_ms().await.unwrap(), 1_000);
        clock.advance_ms(250);
        assert_eq!(store.db_now_ms().await.unwrap(), 1_250);
        assert!(store.schema_status().await.unwrap().is_empty());
        for v in [3, 1, 2] {
            store.state().migrations.insert(v, row(v));
        }
        let versions: Vec<i32> = store
            .schema_status()
            .await
            .unwrap()
            .iter()
            .map(|r| r.version)
            .collect();
        assert_eq!(versions, [1, 2, 3]);
    }
}
