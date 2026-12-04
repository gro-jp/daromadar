//! A test scenario shared by the verifier, checkpoint, report and red-team tests: a `MemAuditLog` chain with a
//! checkpoint writer over a `MemCheckpointStore`, on a simulated clock.

use std::sync::Arc;

use daromadar_types::{IdGen, RunId, SeededIdGen, SimulatedClock, WorkspaceId};

use crate::checkpoint::{Cadence, CheckpointWriter, MemCheckpointStore};
use crate::contract::block_on;
use crate::payloads::RunStatusChanged;
use crate::verify::{VerifyError, VerifyOptions, verify_workspace};
use crate::{
    AuditEvent, AuditLog, AuditTarget, ChainInfo, Checkpoint, MemAuditLog, NewAuditEvent,
    StoredEntry, VerifyReport,
};

/// 2026-01-01T00:00:00Z.
pub(crate) const START_MS: i64 = 1_767_225_600_000;

/// One workspace chain, its checkpoint files and the writer that makes its checkpoints.
pub(crate) struct Scenario {
    pub(crate) clock: Arc<SimulatedClock>,
    pub(crate) log: Arc<MemAuditLog>,
    pub(crate) files: Arc<MemCheckpointStore>,
    pub(crate) writer: CheckpointWriter,
    pub(crate) ws: WorkspaceId,
    ids: SeededIdGen,
    appended: usize,
}

impl Scenario {
    /// A fresh chain (seq 1 is `audit.chain_created`) with spec 08 §19's default cadence.
    pub(crate) fn new() -> Scenario {
        let clock = Arc::new(SimulatedClock::new(START_MS));
        let log = Arc::new(MemAuditLog::new(
            clock.clone(),
            Arc::new(SeededIdGen::new(1)),
        ));
        let files = Arc::new(MemCheckpointStore::new());
        let ids = SeededIdGen::new(2);
        let ws = WorkspaceId::from(ids.new_id());
        block_on(log.ensure_chain(ws)).unwrap();
        let writer = CheckpointWriter::new(
            log.clone(),
            files.clone(),
            log.head_tracker(),
            clock.clone(),
            Cadence::from_config(&crate::AuditConfig::default()),
        );
        Scenario {
            clock,
            log,
            files,
            writer,
            ws,
            ids,
            appended: 0,
        }
    }

    /// A second workspace with its own chain.
    pub(crate) fn new_chain(&self) -> WorkspaceId {
        let ws = WorkspaceId::from(self.ids.new_id());
        block_on(self.log.ensure_chain(ws)).unwrap();
        ws
    }

    /// The `n`-th event of this scenario: a `run.status_changed` with its own `reason_code`.
    pub(crate) fn event(&self, n: usize) -> NewAuditEvent {
        let run = RunId::from(uuid::Uuid::from_u128(0x0e01));
        NewAuditEvent {
            event: AuditEvent::from(RunStatusChanged {
                run_id: run,
                from: "running".into(),
                to: "paused".into(),
                reason_code: format!("step_{n}"),
            }),
            run_id: Some(run),
            actor_id: None,
        }
    }

    /// Appends `n` events to `ws` in one batch, one simulated millisecond after the previous append.
    pub(crate) fn append_to(&mut self, ws: WorkspaceId, n: usize) {
        self.clock.advance_ms(1);
        let events = (self.appended..self.appended + n)
            .map(|i| self.event(i))
            .collect();
        self.appended += n;
        block_on(self.log.append(AuditTarget::Workspace(ws), events)).unwrap();
    }

    /// Appends `n` events to the scenario's chain.
    pub(crate) fn append(&mut self, n: usize) {
        self.append_to(self.ws, n);
    }

    /// `daromadar audit checkpoint` for the scenario's chain; the checkpoint written.
    pub(crate) fn checkpoint(&mut self) -> Checkpoint {
        self.clock.advance_ms(1);
        block_on(self.writer.checkpoint_now(self.ws))
            .unwrap()
            .unwrap()
    }

    pub(crate) fn chain(&self) -> ChainInfo {
        block_on(self.log.chain(self.ws)).unwrap()
    }

    pub(crate) fn entries(&self) -> Vec<StoredEntry> {
        block_on(self.log.read_range(self.ws, 1, u32::MAX)).unwrap()
    }

    pub(crate) fn db_checkpoints(&self) -> Vec<Checkpoint> {
        block_on(self.log.checkpoints(self.ws, 1)).unwrap()
    }

    /// `audit verify --workspace <ws>` with `opts`.
    pub(crate) fn verify_with(&self, opts: &VerifyOptions) -> Result<VerifyReport, VerifyError> {
        block_on(verify_workspace(&*self.log, &*self.files, self.ws, opts))
    }

    /// `audit verify --workspace <ws>`, which must run.
    pub(crate) fn verify(&self) -> VerifyReport {
        self.verify_with(&VerifyOptions::default()).unwrap()
    }

    /// A consistent rewrite from `seq` on (spec 14 ADV-04a): `reason_code` of entry `seq` changed, then the payload
    /// hash and every later link and entry hash recomputed, and the chain head moved to match.
    pub(crate) fn rewrite_from(&self, seq: u64) {
        let tamper = self.log.tamper();
        assert!(tamper.edit_entry(self.ws, seq, |e| {
            e.payload["reason_code"] = serde_json::json!("forged");
        }));
        assert!(tamper.reseal_from(self.ws, seq));
    }
}

/// The codes of a report's listed findings, in order.
pub(crate) fn codes(r: &VerifyReport) -> Vec<&'static str> {
    r.findings.iter().map(|f| f.code.as_str()).collect()
}
