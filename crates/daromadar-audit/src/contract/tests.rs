//! `assert_audit_log_contract!(MemAuditLog)` (spec 08 Tests, fast tier).

use std::sync::Arc;

use daromadar_types::{SeededIdGen, SimulatedClock, WorkspaceId};

use super::AuditLogContractEnv;
use crate::{AuditLog, MemAuditLog};

/// Where the contract's clock starts: 2026-01-01T00:00:00Z.
const START_MS: i64 = 1_767_225_600_000;

struct MemEnv {
    clock: Arc<SimulatedClock>,
    ids: SeededIdGen,
    log: Arc<MemAuditLog>,
}

impl MemEnv {
    fn new() -> MemEnv {
        let clock = Arc::new(SimulatedClock::new(START_MS));
        let log = Arc::new(MemAuditLog::new(
            clock.clone(),
            Arc::new(SeededIdGen::new(1)),
        ));
        MemEnv {
            clock,
            ids: SeededIdGen::new(2),
            log,
        }
    }
}

#[async_trait::async_trait]
impl AuditLogContractEnv for MemEnv {
    fn log(&self) -> Arc<dyn AuditLog> {
        self.log.clone()
    }

    async fn workspace(&self) -> WorkspaceId {
        WorkspaceId::from(daromadar_types::IdGen::new_id(&self.ids))
    }

    async fn clock_behind_head(&self, ws: WorkspaceId, by_ms: u64) {
        let head = self.log.head(ws).await.unwrap();
        self.clock
            .set_ms(head.recorded_at_ms - i64::try_from(by_ms).unwrap());
    }

    async fn tamper_payload(&self, ws: WorkspaceId, seq: u64, payload: serde_json::Value) {
        assert!(
            self.log
                .tamper()
                .edit_entry(ws, seq, |e| e.payload = payload)
        );
    }
}

crate::assert_audit_log_contract!(async { Some(MemEnv::new()) });

#[test]
fn a_none_environment_skips_every_case() {
    super::run_case(
        super::default_runner,
        async { None::<MemEnv> },
        |_| -> super::CaseFuture<'_> { panic!("a skipped case never runs") },
    );
}
