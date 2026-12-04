//! The offline verifier of `daromadar audit verify` (spec 08 §8): [`Verifier`], pure and streaming, and
//! [`verify_workspace`] / [`verify_all`], which feed it from an [`AuditLog`] and a [`CheckpointFileStore`].
//!
//! The verifier checks one chain in one pass and reports every finding (spec 08 §8.2): the genesis (step 1), every
//! entry's sequence, links, time, payload and entry hash (step 2), the chain head (step 3), the purge records
//! (step 4), and the checkpoints of the file against the entries and the database rows (step 6), then states what
//! the checkpoints anchor (step 8).
//!
//! By milestone (spec 08 §8.1, spec 11 §3.4): until `m4-telemetry` the key set K is empty and no `keys.jsonl`, mirror
//! or ClickHouse copy is read. So steps 5 and 7 have nothing to do, every signed checkpoint line or row is
//! `CHECKPOINT_KEY_UNKNOWN` (no genuine signature can exist yet), no checkpoint is a signed anchor, and an
//! accepted restore (§8.6) cannot be valid, so a jump in the checkpoint numbers is always `CHECKPOINT_CHAIN_BROKEN`.
//! [`VerifyOptions::check`] refuses `--keys`, `--trust-key` and `--mirror-dir` (exit 2).

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use daromadar_types::WorkspaceId;

use crate::checkpoint::{CheckpointFileStore, CheckpointLine};
use crate::payloads::AuditPayloadPurged;
use crate::report::{
    AnchorInfo, CheckpointSource, ExternalSource, ExternalSourceReport, ExternalStatus,
    FindingCode as C, Findings, KeyTrust, VerifyExit, VerifyReport,
};
use crate::{
    AuditError, AuditLog, ChainHead, ChainInfo, Checkpoint, EVENT_TYPES, HexDigest, StoredEntry,
    chain,
};

/// How many entries [`verify_workspace`] reads per page (spec 08 §8.2).
pub const PAGE_SIZE: u32 = 10_000;

/// How many times [`verify_workspace`] reads the chain row again when the entries it read run past the head it
/// holds: appends that commit while it reads (a running daemon's) move the head on.
pub const HEAD_REREADS: u32 = 3;

/// The inputs of `daromadar audit verify` beyond the workspace selection (spec 08 §8.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifyOptions {
    /// `--from-checkpoint <n>`: entries up to checkpoint `n`'s seq are checked for sequence, links and time, but
    /// their hashes are not recomputed.
    pub from_checkpoint: Option<u64>,
    /// `--keys <file>` (from `m4-telemetry`).
    pub keys_file: Option<PathBuf>,
    /// `--trust-key <public_key_hex>`, repeatable (from `m4-telemetry`).
    pub trust_keys: Vec<String>,
    /// `--mirror-dir <path>` (from `m4-telemetry`).
    pub mirror_dir: Option<PathBuf>,
}

impl VerifyOptions {
    /// Refuses the flags of later milestones (spec 08 §8.1: exit 2 naming `m4-telemetry`).
    pub fn check(&self) -> Result<(), VerifyError> {
        let later = [
            ("--keys", self.keys_file.is_some()),
            ("--trust-key", !self.trust_keys.is_empty()),
            ("--mirror-dir", self.mirror_dir.is_some()),
        ];
        match later.into_iter().find(|(_, given)| *given) {
            Some((flag, _)) => Err(VerifyError::NotYet { flag }),
            None => Ok(()),
        }
    }
}

/// Why verification could not run (exit 2 or 12, spec 08 §8.3). Tamper evidence is never an error: it is a finding
/// in the [`VerifyReport`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VerifyError {
    /// A flag of a later milestone was given (exit 2).
    #[error("{flag} is accepted from milestone m4-telemetry")]
    NotYet { flag: &'static str },
    /// `--from-checkpoint` names a checkpoint the checkpoint file does not hold (exit 2).
    #[error("--from-checkpoint {0}: the checkpoint file holds no checkpoint #{0}")]
    UnknownCheckpoint(u64),
    /// `--workspace` names a workspace without an audit chain (exit 2).
    #[error("workspace {0} has no audit chain")]
    NoChain(WorkspaceId),
    /// The checkpoint directory is missing while the chain has a checkpoint (exit 12).
    #[error("the checkpoint directory is missing while the chain has checkpoints")]
    CheckpointDirMissing,
    /// The checkpoint file could not be read (exit 12).
    #[error("checkpoint file: {0}")]
    File(#[source] io::Error),
    /// The audit store could not be read, e.g. PostgreSQL is unreachable (exit 12).
    #[error("audit store: {0}")]
    Store(#[source] AuditError),
}

impl VerifyError {
    /// The exit status (spec 09 §9.2).
    pub fn exit(&self) -> VerifyExit {
        match self {
            VerifyError::NotYet { .. }
            | VerifyError::UnknownCheckpoint(_)
            | VerifyError::NoChain(_) => VerifyExit::Usage,
            VerifyError::CheckpointDirMissing | VerifyError::File(_) | VerifyError::Store(_) => {
                VerifyExit::Unavailable
            }
        }
    }
}

/// Verifies the chain of `ws` (spec 08 §8.2): the chain row, the checkpoint rows and the checkpoint file are read
/// first, then the entries in pages of [`PAGE_SIZE`].
///
/// The reads are not one snapshot, and `audit verify` may run while the daemon appends (spec 08 §8.1). An append
/// commits its entries and the chain row's head together (§6.1), so entries that run past the head read first were
/// committed later: the chain row is read again, the entries after the last one read are streamed too, and step 3
/// compares the entries with the head of that later read. This repeats at most [`HEAD_REREADS`] times. Entries past
/// the head of the last read, such as a tail appended without moving the chain row, are still `HEAD_MISMATCH`.
pub async fn verify_workspace(
    log: &dyn AuditLog,
    files: &dyn CheckpointFileStore,
    ws: WorkspaceId,
    opts: &VerifyOptions,
) -> Result<VerifyReport, VerifyError> {
    opts.check()?;
    let info = read_chain(log, ws).await?;
    let db = log.checkpoints(ws, 1).await.map_err(VerifyError::Store)?;
    let lines = match files.read_all(ws) {
        Ok(lines) => lines,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if info.last_checkpoint_no > 0 || !db.is_empty() {
                return Err(VerifyError::CheckpointDirMissing);
            }
            Vec::new()
        }
        Err(e) => return Err(VerifyError::File(e)),
    };
    let mut verifier = Verifier::new(&info, &lines, db, opts)?;
    let mut head = info.head;
    let mut last = stream_entries(log, ws, 1, &mut verifier)
        .await?
        .unwrap_or(0);
    for _ in 0..HEAD_REREADS {
        if last <= head.seq {
            break;
        }
        head = read_chain(log, ws).await?.head;
        if head.seq <= last {
            break;
        }
        let from = last.saturating_add(1);
        last = stream_entries(log, ws, from, &mut verifier)
            .await?
            .unwrap_or(last);
    }
    verifier.set_head(head);
    Ok(verifier.finish())
}

async fn read_chain(log: &dyn AuditLog, ws: WorkspaceId) -> Result<ChainInfo, VerifyError> {
    log.chain(ws).await.map_err(|e| match e {
        AuditError::ChainNotFound(w) => VerifyError::NoChain(w),
        other => VerifyError::Store(other),
    })
}

/// Pushes the entries of `ws` from seq `from` on into `verifier`, a page of [`PAGE_SIZE`] at a time, until a page
/// is not full. Returns the seq of the last entry read, `None` when there was none.
async fn stream_entries(
    log: &dyn AuditLog,
    ws: WorkspaceId,
    mut from: u64,
    verifier: &mut Verifier,
) -> Result<Option<u64>, VerifyError> {
    let mut last = None;
    loop {
        let page = log
            .read_range(ws, from, PAGE_SIZE)
            .await
            .map_err(VerifyError::Store)?;
        let Some(top) = page.last().map(|e| e.header.seq) else {
            break;
        };
        for e in &page {
            verifier.push(e);
        }
        last = Some(top);
        let next = top.saturating_add(1);
        let full = u32::try_from(page.len()).is_ok_and(|n| n == PAGE_SIZE);
        if !full || next <= from {
            break;
        }
        from = next;
    }
    Ok(last)
}

/// Verifies every chain (`audit verify --all`), in the order [`AuditLog::workspaces`] returns them.
pub async fn verify_all(
    log: &dyn AuditLog,
    files: &dyn CheckpointFileStore,
    opts: &VerifyOptions,
) -> Result<Vec<VerifyReport>, VerifyError> {
    opts.check()?;
    let mut reports = Vec::new();
    for ws in log.workspaces().await.map_err(VerifyError::Store)? {
        reports.push(verify_workspace(log, files, ws, opts).await?);
    }
    Ok(reports)
}

/// A purged entry, kept for the purge checks of step 4.
#[derive(Debug)]
struct Purged {
    seq: u64,
    /// The header's `payload_hash`: the original payload's.
    original: [u8; 32],
    /// The hash of the stored (redacted) payload; `None` when it does not hash at all.
    stored: Option<[u8; 32]>,
    purge_seq: u64,
}

/// The pure, streaming verifier of one chain (spec 08 §8.2). Build it with the chain row, the checkpoint file's
/// lines and the database's checkpoint rows, [`push`](Self::push) every entry in seq order, then
/// [`finish`](Self::finish). It keeps per entry only what the purge and checkpoint checks need later.
///
/// A store reports an entry whose payload row is missing with a `null` payload: a stored payload is never null,
/// also not after a purge (spec 08 §5.4), so `null` can only mean the row is gone (`PAYLOAD_MISSING`).
#[derive(Debug)]
pub struct Verifier {
    info: ChainInfo,
    /// The file checkpoints, one per number: the signed line preferred, else the first.
    file: BTreeMap<u64, CheckpointLine>,
    db: Vec<Checkpoint>,
    /// `--from-checkpoint`: entries up to this seq are not re-hashed.
    trust_through: u64,
    /// The seqs the file checkpoints anchor, with the `(entry_hash, recorded_at_ms)` read at that seq.
    anchored: BTreeMap<u64, Option<([u8; 32], i64)>>,
    prev: [u8; 32],
    expect: u64,
    last_t: i64,
    entries_checked: u64,
    purged: Vec<Purged>,
    /// Every `audit.payload_purged` entry, by seq; `None` when its payload is not a purge record.
    records: BTreeMap<u64, Option<AuditPayloadPurged>>,
    findings: Findings,
}

impl Verifier {
    /// Starts the verification of `info`'s chain: step 1 (the genesis), and the parse of the checkpoint file.
    pub fn new(
        info: &ChainInfo,
        file_lines: &[String],
        db: Vec<Checkpoint>,
        opts: &VerifyOptions,
    ) -> Result<Verifier, VerifyError> {
        opts.check()?;
        let mut findings = Findings::default();
        let genesis = chain::genesis_hash(info.chain_id, info.workspace_id, info.created_at_ms);
        if genesis != info.genesis_hash {
            findings.add(
                C::GenesisMismatch,
                None,
                None,
                "the stored genesis hash does not recompute",
            );
        }
        let file = read_file(file_lines, &mut findings);
        let trust_through = match opts.from_checkpoint {
            None => 0,
            Some(n) => file
                .get(&n)
                .map(|l| l.checkpoint.seq)
                .ok_or(VerifyError::UnknownCheckpoint(n))?,
        };
        let anchored = file.values().map(|l| (l.checkpoint.seq, None)).collect();
        Ok(Verifier {
            info: *info,
            file,
            db,
            trust_through,
            anchored,
            // Step 2 starts from the recomputed genesis, not the stored one.
            prev: genesis,
            expect: 1,
            last_t: i64::MIN,
            entries_checked: 0,
            purged: Vec::new(),
            records: BTreeMap::new(),
            findings,
        })
    }

    /// Step 2 for one entry, in seq order. A seq out of order is reported at the seq expected there, and the
    /// verifier continues after the seq it found.
    pub fn push(&mut self, e: &StoredEntry) {
        let h = &e.header;
        let seq = h.seq;
        let at = Some(seq);
        self.entries_checked += 1;
        if seq > self.expect {
            let detail = format!("seq {}..{} missing", self.expect, seq - 1);
            self.findings
                .add(C::SeqGap, Some(self.expect), None, detail);
        } else if seq < self.expect {
            let detail = format!("found seq {seq} where seq {} was expected", self.expect);
            self.findings
                .add(C::SeqDuplicate, Some(self.expect), None, detail);
        }
        if h.prev_hash != self.prev {
            self.findings.add(
                C::PrevHashMismatch,
                at,
                None,
                "prev_hash is not the previous entry's hash",
            );
        }
        if h.recorded_at_ms < self.last_t {
            self.findings.add(
                C::TimeRegression,
                at,
                None,
                "recorded_at_ms is earlier than the previous entry's",
            );
        }
        let rehash = seq > self.trust_through;
        if e.payload.is_null() {
            self.findings
                .add(C::PayloadMissing, at, None, "the entry has no payload row");
        } else if let Some(purge_seq) = e.purge_seq {
            self.purged.push(Purged {
                seq,
                original: h.payload_hash,
                stored: chain::payload_hash(&h.event_type, e.payload_version, &e.payload).ok(),
                purge_seq,
            });
        } else if rehash
            && chain::payload_hash(&h.event_type, e.payload_version, &e.payload).ok()
                != Some(h.payload_hash)
        {
            self.findings.add(
                C::PayloadHashMismatch,
                at,
                None,
                "the payload does not hash to payload_hash",
            );
        }
        if rehash && chain::entry_hash(&h.entry_header()) != h.entry_hash {
            self.findings.add(
                C::EntryHashMismatch,
                at,
                None,
                "entry_hash does not recompute",
            );
        }
        if EVENT_TYPES.binary_search(&h.event_type.as_str()).is_err() {
            self.findings.add(
                C::UnknownEventType,
                at,
                None,
                "the event type is not in the catalogue; still hashed",
            );
        }
        if h.event_type == "audit.payload_purged" {
            let record = serde_json::from_value::<AuditPayloadPurged>(e.payload.clone()).ok();
            self.records.entry(seq).or_insert(record);
        }
        if let Some(slot) = self.anchored.get_mut(&seq)
            && slot.is_none()
        {
            *slot = Some((h.entry_hash, h.recorded_at_ms));
        }
        self.prev = h.entry_hash;
        self.expect = seq.saturating_add(1);
        self.last_t = h.recorded_at_ms;
    }

    /// Replaces the chain row's head that step 3 compares the entries with. [`verify_workspace`] passes the head of a
    /// chain row read after the entries, so that appends committed while it read them are not `HEAD_MISMATCH`.
    pub fn set_head(&mut self, head: ChainHead) {
        self.info.head = head;
    }

    /// Steps 3, 4, 6 and 8, and the report.
    pub fn finish(mut self) -> VerifyReport {
        let head_seq = self.expect - 1;
        // Step 3: the chain row's head.
        if self.info.head.seq != head_seq || self.info.head.hash != self.prev {
            let detail = format!(
                "the chain row's head is seq {}; the entries end at seq {head_seq}",
                self.info.head.seq
            );
            self.findings
                .add(C::HeadMismatch, Some(self.info.head.seq), None, detail);
        }
        self.check_purges();
        let unsigned = self.check_checkpoints(head_seq);
        self.check_db_rows();
        // Step 8. K is empty until m4-telemetry, so no checkpoint is a signed anchor.
        let unsigned_anchor = unsigned.anchor.map(|(no, seq)| AnchorInfo {
            checkpoint_no: no,
            seq,
            signed_at_ms: None,
            key_id: None,
            source: CheckpointSource::File,
        });
        let tail_from = |seq: u64| (seq < head_seq).then_some((seq + 1, head_seq));
        let unanchored_tail = tail_from(0);
        let db_only_tail = tail_from(unsigned_anchor.map_or(0, |a| a.seq));
        let detail = match &unsigned_anchor {
            Some(a) => format!(
                "no signed checkpoint; the newest unsigned checkpoint is #{} at seq {}",
                a.checkpoint_no, a.seq
            ),
            None => "no checkpoint".to_owned(),
        };
        self.findings.add(C::NoCheckpoint, None, None, detail);
        if let Some((lo, hi)) = unsigned.range {
            let n = unsigned.count;
            let detail = format!(
                "{n} checkpoint{}, #{lo}..#{hi}",
                if n == 1 { "" } else { "s" }
            );
            self.findings.add(C::UnsignedCheckpoint, None, None, detail);
        }
        VerifyReport {
            chain_id: self.info.chain_id,
            workspace_id: self.info.workspace_id,
            entries_checked: self.entries_checked,
            head_seq,
            head_hash: HexDigest(self.prev),
            purged_payloads: u64::try_from(self.purged.len()).unwrap_or(u64::MAX),
            anchor: None,
            unanchored_tail,
            unsigned_anchor,
            db_only_tail,
            pending_checkpoints: u32::try_from(unsigned.count).unwrap_or(u32::MAX),
            key_trust: KeyTrust::None,
            external: vec![
                ExternalSourceReport {
                    source: ExternalSource::Clickhouse,
                    status: ExternalStatus::Disabled,
                },
                ExternalSourceReport {
                    source: ExternalSource::Mirror,
                    status: ExternalStatus::Disabled,
                },
            ],
            findings: self.findings.list,
            error_count: self.findings.errors,
            warning_count: self.findings.warnings,
        }
    }

    /// Step 4: every purged entry's records, newest first, each naming the entry and its original payload hash,
    /// each older than the record that names it; and the stored payload hashes to the newest record's
    /// `redacted_payload_hash`.
    fn check_purges(&mut self) {
        for p in &self.purged {
            let mut r = p.purge_seq;
            let mut upper = u64::MAX;
            let mut newest: Option<[u8; 32]> = None;
            loop {
                let record = self.records.get(&r).and_then(Option::as_ref).filter(|rec| {
                    r > p.seq
                        && r < upper
                        && rec.target_seq == p.seq
                        && rec.target_payload_hash.0 == p.original
                });
                let Some(rec) = record else {
                    let detail = format!("seq {r} is not a purge record of this entry");
                    self.findings
                        .add(C::PurgeWithoutRecord, Some(p.seq), None, detail);
                    break;
                };
                newest.get_or_insert(rec.redacted_payload_hash.0);
                upper = r;
                match rec.prior_purge_seq {
                    Some(prior) => r = prior,
                    None => break,
                }
            }
            if let Some(redacted) = newest
                && p.stored != Some(redacted)
            {
                let detail = format!(
                    "the stored payload does not hash to the redacted_payload_hash of the record at seq {}",
                    p.purge_seq
                );
                self.findings
                    .add(C::PurgedPayloadMismatch, Some(p.seq), None, detail);
            }
        }
    }

    /// Step 6 over the file checkpoints, in number order. Returns what step 8 needs about the unsigned ones.
    fn check_checkpoints(&mut self, head_seq: u64) -> Unsigned {
        let mut unsigned = Unsigned::default();
        let mut prev: Option<(u64, Option<[u8; 32]>)> = None;
        for (&no, line) in &self.file {
            let cp = &line.checkpoint;
            let at = Some(no);
            let mut broken: Vec<String> = Vec::new();
            let digest = cp.digest().ok();
            if (cp.chain_id, cp.workspace_id) != (self.info.chain_id, self.info.workspace_id) {
                broken.push("the line names another chain".to_owned());
            }
            if digest != Some(line.digest) {
                broken.push("the line's digest does not recompute".to_owned());
            }
            let expected_no = prev.map_or(1, |(n, _)| n + 1);
            if no != expected_no {
                broken.push(match prev {
                    Some((n, _)) => format!("checkpoint #{no} follows #{n}"),
                    None => format!("the checkpoints start at #{no}, not #1"),
                });
            } else if cp.prev_digest != prev.and_then(|(_, d)| d) {
                broken.push("prev_digest is not the previous checkpoint's digest".to_owned());
            }
            let mut passed = broken.is_empty();
            for detail in broken {
                self.findings
                    .add(C::CheckpointChainBroken, Some(cp.seq), at, detail);
            }
            if cp.signature.is_some() {
                self.findings.add(
                    C::CheckpointKeyUnknown,
                    Some(cp.seq),
                    at,
                    "signed, but no signing key is trusted before m4-telemetry",
                );
                passed = false;
            } else {
                unsigned.count += 1;
                unsigned.range = Some((unsigned.range.map_or(no, |(lo, _)| lo), no));
            }
            if cp.seq > head_seq {
                let detail = format!("anchors seq {}; the chain ends at seq {head_seq}", cp.seq);
                self.findings
                    .add(C::CheckpointBeyondHead, Some(cp.seq), at, detail);
                passed = false;
            } else if self.anchored.get(&cp.seq).copied().flatten()
                != Some((cp.entry_hash, cp.entry_recorded_at_ms))
            {
                self.findings.add(
                    C::CheckpointHashMismatch,
                    Some(cp.seq),
                    at,
                    "the anchored entry's hash or time differs from the checkpoint",
                );
                passed = false;
            }
            if passed && cp.signature.is_none() {
                unsigned.anchor = Some((no, cp.seq));
            }
            prev = Some((no, digest));
        }
        unsigned
    }

    /// Step 6, D against F: every database row equals its file line; a row the file lacks is
    /// `CHECKPOINT_FILE_MISSING`; a signed row is `CHECKPOINT_KEY_UNKNOWN` unless its file line, already reported,
    /// carries the same signature.
    fn check_db_rows(&mut self) {
        for d in &self.db {
            let at = Some(d.checkpoint_no);
            let line = self.file.get(&d.checkpoint_no).map(|l| &l.checkpoint);
            match line {
                None => self.findings.add(
                    C::CheckpointFileMissing,
                    Some(d.seq),
                    at,
                    "the database row has no line in the checkpoint file",
                ),
                Some(f) if f != d => self.findings.add(
                    C::CheckpointDbMismatch,
                    Some(d.seq),
                    at,
                    "the database row differs from the file line",
                ),
                Some(_) => {}
            }
            if d.signature.is_some() && line.is_none_or(|f| f.signature != d.signature) {
                self.findings.add(
                    C::CheckpointKeyUnknown,
                    Some(d.seq),
                    at,
                    "the database row is signed, but no signing key is trusted before m4-telemetry",
                );
            }
        }
    }
}

/// The unsigned file checkpoints: how many, their number range, and the newest that passed every check of step 6
/// as `(checkpoint_no, seq)`.
#[derive(Debug, Default)]
struct Unsigned {
    count: u64,
    range: Option<(u64, u64)>,
    anchor: Option<(u64, u64)>,
}

/// Parses the checkpoint file into one line per number: the signed line when there is one, else the first. A line
/// that does not parse, and a second line of a number whose digest differs from the chosen line's, are
/// `CHECKPOINT_CHAIN_BROKEN`: the checkpoints' own hash chain is broken or forked.
fn read_file(lines: &[String], findings: &mut Findings) -> BTreeMap<u64, CheckpointLine> {
    let mut by_no: BTreeMap<u64, Vec<CheckpointLine>> = BTreeMap::new();
    for (i, text) in lines.iter().enumerate() {
        match CheckpointLine::parse(text) {
            Ok(line) => by_no
                .entry(line.checkpoint.checkpoint_no)
                .or_default()
                .push(line),
            Err(e) => findings.add(
                C::CheckpointChainBroken,
                None,
                None,
                format!("line {} of the checkpoint file: {e}", i + 1),
            ),
        }
    }
    let mut file = BTreeMap::new();
    for (no, mut versions) in by_no {
        let pick = versions
            .iter()
            .position(|l| l.checkpoint.signature.is_some())
            .unwrap_or(0);
        let chosen = versions.swap_remove(pick);
        if versions.iter().any(|l| l.digest != chosen.digest) {
            findings.add(
                C::CheckpointChainBroken,
                None,
                Some(no),
                "the checkpoint file holds lines with different digests for this number",
            );
        }
        file.insert(no, chosen);
    }
    file
}

#[cfg(test)]
mod tests;
