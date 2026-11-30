//! `assert_journal_contract!` against `PgJournal` (spec 01 §13.2, §Tests "Integration tier"): every contract case
//! on its own migrated database, with the fake clock, the generic grant rule applied, and the store's pool
//! connected as `daromadar_app` (the fake-clock helper keeps its owner connection).

use std::sync::Arc;

use zaamin_core::testkit::ContractEnv;
use zaamin_core::{JournalStore, WakeSignal};
use zaamin_pg::PgWakeSignal;

use super::env::PgEnv;

/// A [`PgEnv`] for one contract case; the database is dropped when the case ends.
struct PgContractEnv {
    env: Option<PgEnv>,
}

impl PgContractEnv {
    fn env(&self) -> &PgEnv {
        self.env.as_ref().expect("environment present until drop")
    }
}

/// The `$make_env` of the contract macro: `None` (skip) when PostgreSQL is not configured.
async fn create() -> Option<PgContractEnv> {
    PgEnv::new()
        .await
        .map(|env| PgContractEnv { env: Some(env) })
}

#[async_trait::async_trait]
impl ContractEnv for PgContractEnv {
    fn store(&self) -> Arc<dyn JournalStore> {
        self.env().dyn_store()
    }

    fn store_with_payload_max(&self, max_bytes: u32) -> Arc<dyn JournalStore> {
        let store = zaamin_pg::PgJournal::clone(&self.env().store);
        Arc::new(store.with_payload_max(max_bytes))
    }

    async fn now_ms(&self) -> i64 {
        self.env().now().await
    }

    async fn advance_ms(&self, ms: u64) {
        self.env().advance(ms).await;
    }

    fn wake(&self) -> Arc<dyn WakeSignal> {
        Arc::new(PgWakeSignal::from_pool(&self.env().app))
    }
}

impl Drop for PgContractEnv {
    fn drop(&mut self) {
        if let Some(env) = self.env.take() {
            let PgEnv {
                db,
                owner,
                app,
                store,
            } = env;
            drop((store, app, owner));
            db.teardown_blocking();
        }
    }
}

zaamin_core::assert_journal_contract!(create());
