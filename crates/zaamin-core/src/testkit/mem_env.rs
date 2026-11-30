//! `MemEnv`: the contract environment over `MemJournal` and a `SimulatedClock`.

use std::sync::Arc;

use super::clock::{SeqIdGen, SimulatedClock};
use super::contract::{CONTRACT_START_MS, ContractEnv};
use crate::inject::Sleeper;
use crate::mem::{MemJournal, MemWake};
use crate::store::JournalStore;
use crate::wake::WakeSignal;

/// A fresh `MemJournal` whose store clock is a [`SimulatedClock`] starting at [`CONTRACT_START_MS`] and whose
/// generated ids come from a [`SeqIdGen`].
#[derive(Debug, Clone)]
pub struct MemEnv {
    /// The store clock (also usable as the workers' clock and sleeper).
    pub clock: Arc<SimulatedClock>,
    /// The store's id generator.
    pub ids: Arc<SeqIdGen>,
    /// The store.
    pub journal: Arc<MemJournal>,
}

impl MemEnv {
    /// A new environment with an empty store.
    #[must_use]
    pub fn new() -> Self {
        let clock = SimulatedClock::new(CONTRACT_START_MS);
        let ids = Arc::new(SeqIdGen::new());
        let journal = MemJournal::new(clock.clone(), ids.clone());
        Self {
            clock,
            ids,
            journal,
        }
    }

    /// The store's wake signal, whose subscriptions time out through the simulated clock.
    #[must_use]
    pub fn mem_wake(&self) -> MemWake {
        let sleeper: Arc<dyn Sleeper> = self.clock.clone();
        self.journal.wake().with_sleeper(sleeper)
    }
}

impl Default for MemEnv {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl ContractEnv for MemEnv {
    fn store(&self) -> Arc<dyn JournalStore> {
        self.journal.clone()
    }

    fn store_with_payload_max(&self, max_bytes: u32) -> Arc<dyn JournalStore> {
        MemJournal::new_with_payload_max(self.clock.clone(), self.ids.clone(), max_bytes)
    }

    async fn now_ms(&self) -> i64 {
        crate::inject::Clock::now_ms(self.clock.as_ref())
    }

    async fn advance_ms(&self, ms: u64) {
        self.clock.advance_ms(ms);
    }

    fn wake(&self) -> Arc<dyn WakeSignal> {
        Arc::new(self.mem_wake())
    }
}
