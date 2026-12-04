//! Creating checkpoints (spec 08 §7.3, §7.4): the cadence, the write order (the file line first, then the
//! `audit_checkpoints` row and `audit.checkpoint_written`), and the startup reconciliation of file lines that a crash
//! left without their row.
//!
//! Until `m4-telemetry` every checkpoint is created unsigned (spec 08 §7, spec 11 §3.4): there is no signer, no
//! mirror and no outbox record. The daemon owns one [`CheckpointWriter`]: its supervisor calls
//! [`CheckpointWriter::tick`] every 30 s, `daromadar audit checkpoint` calls [`CheckpointWriter::checkpoint_now`],
//! clean shutdown calls [`CheckpointWriter::shutdown`] before the database pool closes, and startup calls
//! [`CheckpointWriter::reconcile_startup`] after the head tracker is seeded. The methods take `&mut self`, so two of
//! them never write the same chain at once.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::sync::Arc;

use daromadar_types::{Clock, WorkspaceId};
use uuid::Uuid;

use crate::{AuditConfig, AuditError, AuditLog, ChainHead, ChainInfo, Checkpoint, HeadTracker};

mod file;

pub use file::{CheckpointFileStore, CheckpointLine, LINE_FORMAT, LineError, MemCheckpointStore};

/// The two timed rules of spec 08 §7.3, from the `[audit]` table (§19).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Cadence {
    /// `audit.checkpoint_every_events`.
    pub every_events: u64,
    /// `audit.checkpoint_every`, in ms.
    pub every_ms: u64,
}

impl Cadence {
    /// The cadence `cfg` configures.
    pub fn from_config(cfg: &AuditConfig) -> Cadence {
        Cadence {
            every_events: cfg.checkpoint_every_events,
            every_ms: cfg.checkpoint_every.as_ms(),
        }
    }

    /// Why a checkpoint of `info`'s chain at `head` is due at `now_ms`, if it is (spec 08 §7.3):
    /// `head − last_checkpoint_seq ≥ every_events`, or `every_ms` elapsed since the last checkpoint (since the
    /// chain's creation before the first) while the chain grew by more than the last checkpoint's own
    /// `audit.checkpoint_written`.
    ///
    /// The event rule also needs the chain to have grown by more than that one event, so an `every_events` below 2
    /// acts as 2. Spec 08 §19 sets no lower bound; without this, 0 or 1 would make an idle chain checkpoint itself
    /// at every tick, which is what §7.3's `+1` rule is there to prevent.
    pub fn due(&self, info: &ChainInfo, head: &ChainHead, now_ms: i64) -> Option<Trigger> {
        let grown = head.seq.saturating_sub(info.last_checkpoint_seq);
        if grown >= self.every_events && grown > 1 {
            return Some(Trigger::Events);
        }
        let since = info.last_checkpoint_at_ms.unwrap_or(info.created_at_ms);
        let elapsed = u64::try_from(now_ms.saturating_sub(since)).unwrap_or(0);
        (elapsed >= self.every_ms && grown > 1).then_some(Trigger::Interval)
    }
}

/// What caused a checkpoint (spec 08 §7.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// `audit.checkpoint_every_events` reached.
    Events,
    /// `audit.checkpoint_every` elapsed with new events.
    Interval,
    /// Clean shutdown (SIGTERM, SIGINT).
    Shutdown,
    /// `daromadar audit checkpoint`.
    Requested,
}

/// Why a checkpoint could not be created or reconciled. Messages name the step, never payload content.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckpointError {
    /// The checkpoint file could not be read or appended to.
    #[error("checkpoint file: {0}")]
    File(#[source] io::Error),
    /// The audit store failed.
    #[error("audit store: {0}")]
    Store(#[from] AuditError),
    /// The checkpoint could not be encoded.
    #[error("checkpoint encoding failed")]
    Encoding,
}

/// The result of one [`CheckpointWriter::tick`] or [`CheckpointWriter::shutdown`]: the checkpoints written, and the
/// chains that failed (each is tried again at the next call).
#[derive(Debug, Default)]
pub struct WriteReport {
    pub written: Vec<Checkpoint>,
    pub failed: Vec<(WorkspaceId, CheckpointError)>,
}

/// The result of [`CheckpointWriter::reconcile_startup`] (spec 08 §7.4 step 5).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// File lines inserted as rows, `(workspace, checkpoint_no)`, in order.
    pub inserted: Vec<(WorkspaceId, u64)>,
    /// Per chain, how many file lines numbered past the database's last checkpoint stay in the file only: lines
    /// beyond the database head (an older database restored under newer checkpoints), signed lines, and lines that
    /// do not chain to the database's checkpoints. The verifier reports them.
    pub left_in_file: Vec<(WorkspaceId, u64)>,
}

/// A checkpoint built but not yet stored completely; retried before the chain gets a new one, so a checkpoint
/// number never gets two different lines.
#[derive(Clone, Debug)]
struct Pending {
    cp: Checkpoint,
    line: String,
    file_written: bool,
}

/// Creates the checkpoints of every chain (spec 08 §7.3, §7.4). See the module documentation for who calls what.
pub struct CheckpointWriter {
    log: Arc<dyn AuditLog>,
    files: Arc<dyn CheckpointFileStore>,
    tracker: HeadTracker,
    clock: Arc<dyn Clock>,
    cadence: Cadence,
    /// `CreatedCheckpoints` of spec 08 §7.4 step 2: the digest of every checkpoint this process built, for the life
    /// of the process.
    created: BTreeMap<(Uuid, u64), [u8; 32]>,
    pending: BTreeMap<WorkspaceId, Pending>,
}

impl fmt::Debug for CheckpointWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckpointWriter")
            .field("cadence", &self.cadence)
            .field("created", &self.created.len())
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl CheckpointWriter {
    /// A writer over `log` and `files` that takes heads from `tracker` (the one the stores append through) and the
    /// time from `clock`.
    pub fn new(
        log: Arc<dyn AuditLog>,
        files: Arc<dyn CheckpointFileStore>,
        tracker: HeadTracker,
        clock: Arc<dyn Clock>,
        cadence: Cadence,
    ) -> CheckpointWriter {
        CheckpointWriter {
            log,
            files,
            tracker,
            clock,
            cadence,
            created: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }

    /// The digest of checkpoint `no` of `chain_id`, if this process built it (`CreatedCheckpoints`, spec 08 §7.4
    /// step 2; the `process_memory` signing basis of §7.5 from `m4-telemetry`).
    pub fn created_digest(&self, chain_id: Uuid, no: u64) -> Option<[u8; 32]> {
        self.created.get(&(chain_id, no)).copied()
    }

    /// The supervisor's tick: a checkpoint for every chain whose cadence rule is due (spec 08 §7.3). A chain whose
    /// previous checkpoint was left half written gets that one stored first, and a new one at the next tick. Fails
    /// only when the list of chains cannot be read; a chain that fails is listed in the report.
    pub async fn tick(&mut self) -> Result<WriteReport, CheckpointError> {
        let now_ms = self.clock.now_ms();
        let cadence = self.cadence;
        self.each_chain(|info, head| cadence.due(info, head, now_ms))
            .await
    }

    /// Clean shutdown, before the database pool closes: a checkpoint for every chain that grew by more than its last
    /// checkpoint's own `audit.checkpoint_written` (spec 08 §7.3).
    pub async fn shutdown(&mut self) -> Result<WriteReport, CheckpointError> {
        self.each_chain(|info, head| {
            (head.seq > info.last_checkpoint_seq.saturating_add(1)).then_some(Trigger::Shutdown)
        })
        .await
    }

    /// `daromadar audit checkpoint`: a checkpoint of `ws` now, unless its head is already the last checkpoint's
    /// entry (`Ok(None)`, also for a chain the head tracker does not know). When an earlier call left a checkpoint
    /// of `ws` half written, that one is stored and returned instead.
    pub async fn checkpoint_now(
        &mut self,
        ws: WorkspaceId,
    ) -> Result<Option<Checkpoint>, CheckpointError> {
        self.write_if(ws, &|info, head| {
            (head.seq > info.last_checkpoint_seq).then_some(Trigger::Requested)
        })
        .await
    }

    async fn each_chain(
        &mut self,
        rule: impl Fn(&ChainInfo, &ChainHead) -> Option<Trigger> + Sync,
    ) -> Result<WriteReport, CheckpointError> {
        let mut report = WriteReport::default();
        for ws in self.log.workspaces().await? {
            match self.write_if(ws, &rule).await {
                Ok(Some(cp)) => report.written.push(cp),
                Ok(None) => {}
                Err(e) => report.failed.push((ws, e)),
            }
        }
        Ok(report)
    }

    /// Stores a pending checkpoint of `ws` if there is one; otherwise, when `rule` says one is due at the tracker's
    /// head, builds and writes a new one (spec 08 §7.4 steps 1 to 4).
    async fn write_if(
        &mut self,
        ws: WorkspaceId,
        rule: &(dyn Fn(&ChainInfo, &ChainHead) -> Option<Trigger> + Sync),
    ) -> Result<Option<Checkpoint>, CheckpointError> {
        if let Some(p) = self.pending.get(&ws).cloned() {
            self.store(ws, p).await?;
            return Ok(self.pending.remove(&ws).map(|p| p.cp));
        }
        // Step 1: the head this process last committed or adopted, never a fresh read of the database head.
        let Some(head) = self.tracker.expected_head(ws) else {
            return Ok(None);
        };
        let info = self.log.chain(ws).await?;
        if rule(&info, &head).is_none() || head.seq <= info.last_checkpoint_seq {
            return Ok(None);
        }
        // Step 2: number and previous digest, recorded in CreatedCheckpoints.
        let prev_digest = match info.last_checkpoint_no {
            0 => None,
            last => Some(self.digest_of(ws, info.chain_id, last).await?),
        };
        let cp = Checkpoint {
            chain_id: info.chain_id,
            workspace_id: ws,
            checkpoint_no: info.last_checkpoint_no + 1,
            seq: head.seq,
            entry_hash: head.hash,
            entry_recorded_at_ms: head.recorded_at_ms,
            created_at_ms: self.clock.now_ms(),
            prev_digest,
            signature: None,
        };
        let line = CheckpointLine::new(&cp).map_err(|_| CheckpointError::Encoding)?;
        let text = line.encode().map_err(|_| CheckpointError::Encoding)?;
        self.created
            .insert((cp.chain_id, cp.checkpoint_no), line.digest);
        let p = Pending {
            cp: cp.clone(),
            line: text,
            file_written: false,
        };
        self.pending.insert(ws, p.clone());
        self.store(ws, p).await?;
        self.pending.remove(&ws);
        Ok(Some(cp))
    }

    /// Steps 3 and 4: the file line first, then the row with `audit.checkpoint_written`. What failed stays pending.
    async fn store(&mut self, ws: WorkspaceId, p: Pending) -> Result<(), CheckpointError> {
        if !p.file_written {
            self.files
                .append(ws, &p.line)
                .map_err(CheckpointError::File)?;
            if let Some(pending) = self.pending.get_mut(&ws) {
                pending.file_written = true;
            }
        }
        self.log.put_checkpoint(&p.cp).await?;
        Ok(())
    }

    /// The digest of checkpoint `no`: from `CreatedCheckpoints` when this process built it, else recomputed from
    /// its row.
    async fn digest_of(
        &self,
        ws: WorkspaceId,
        chain_id: Uuid,
        no: u64,
    ) -> Result<[u8; 32], CheckpointError> {
        if let Some(d) = self.created_digest(chain_id, no) {
            return Ok(d);
        }
        let row = self
            .log
            .checkpoints(ws, no)
            .await?
            .into_iter()
            .find(|c| c.checkpoint_no == no)
            .ok_or_else(|| {
                AuditError::Storage(format!(
                    "audit_checkpoints: checkpoint {no} of the chain position is missing"
                ))
            })?;
        row.digest().map_err(|_| CheckpointError::Encoding)
    }

    /// Startup (spec 08 §7.4 step 5), after the head tracker is seeded: for every chain, the file lines numbered
    /// `last_checkpoint_no + 1, + 2, …` that a crash between the file write and the row left without their row are
    /// inserted, each only when its digest recomputes, it chains to the previous checkpoint and its `(seq,
    /// entry_hash)` names an entry at or below the database head. The first line that fails stops the chain's
    /// reconciliation; it and the lines after it stay in the file only. Signed lines are never inserted before
    /// `m4-telemetry`, because no signature can exist yet. The lines are not added to `CreatedCheckpoints`.
    pub async fn reconcile_startup(&mut self) -> Result<ReconcileReport, CheckpointError> {
        let mut report = ReconcileReport::default();
        for ws in self.log.workspaces().await? {
            let lines = match self.files.read_all(ws) {
                Ok(lines) => lines,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(CheckpointError::File(e)),
            };
            // The first line of each number, with whether its digest recomputes.
            let mut by_no: BTreeMap<u64, (Checkpoint, bool)> = BTreeMap::new();
            for line in lines.iter().filter_map(|l| CheckpointLine::parse(l).ok()) {
                let digest_ok = line.checkpoint.digest().ok() == Some(line.digest);
                by_no
                    .entry(line.checkpoint.checkpoint_no)
                    .or_insert((line.checkpoint, digest_ok));
            }
            let info = self.log.chain(ws).await?;
            let mut last = info.last_checkpoint_no;
            let mut last_seq = info.last_checkpoint_seq;
            let mut prev = match last {
                0 => None,
                no => Some(self.digest_of(ws, info.chain_id, no).await?),
            };
            while let Some((cp, digest_ok)) = by_no.get(&(last + 1)) {
                if !*digest_ok || cp.seq < last_seq || !self.insertable(&info, cp, prev).await? {
                    break;
                }
                self.log.put_checkpoint(cp).await?;
                report.inserted.push((ws, cp.checkpoint_no));
                prev = Some(cp.digest().map_err(|_| CheckpointError::Encoding)?);
                last += 1;
                last_seq = cp.seq;
            }
            let left = by_no.range(last + 1..).count();
            if left > 0 {
                report
                    .left_in_file
                    .push((ws, u64::try_from(left).unwrap_or(u64::MAX)));
            }
        }
        Ok(report)
    }

    /// Whether a file line may become the chain's next row (see [`Self::reconcile_startup`]).
    async fn insertable(
        &self,
        info: &ChainInfo,
        cp: &Checkpoint,
        prev: Option<[u8; 32]>,
    ) -> Result<bool, CheckpointError> {
        if cp.signature.is_some()
            || cp.chain_id != info.chain_id
            || cp.workspace_id != info.workspace_id
            || cp.prev_digest != prev
            || cp.seq > info.head.seq
        {
            return Ok(false);
        }
        let entry = self
            .log
            .read_range(info.workspace_id, cp.seq, 1)
            .await?
            .into_iter()
            .next();
        Ok(entry.is_some_and(|e| e.header.seq == cp.seq && e.header.entry_hash == cp.entry_hash))
    }
}

#[cfg(test)]
mod tests;
