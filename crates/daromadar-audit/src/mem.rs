//! `MemAuditLog`, the in-memory [`AuditLog`] (spec 08 §6.2, §10), and its transaction API [`MemAuditTx`].
//!
//! One `std::sync::Mutex` guards every chain; the injected [`Clock`] gives `now_ms` and [`crate::chain::seal`] seals,
//! exactly as in PostgreSQL. `MemControlStore` (spec 13) takes the mutex with [`MemAuditLog::begin_tx`] while it
//! applies its own state change, appends its `Emit.audit` through [`MemAuditTx::append`] and calls
//! [`MemAuditTx::commit`] once the change is applied, so mem atomicity matches PostgreSQL. Dropping a `MemAuditTx`
//! without `commit()` discards its entries (the rollback path). Appends follow the head-tracking protocol of
//! spec 08 §6.4 through the log's [`HeadTracker`], so its rules are tested in the fast tier.
//!
//! Under `cfg(test)` and feature `test-util` (spec 00 §3.4) the log also has the failure hook
//! ([`MemAuditLog::fail_next_appends`]), the tamper handle ([`MemAuditLog::tamper`]) and a simulated restart of the
//! tracker ([`MemAuditLog::restart_tracker`]).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use daromadar_types::{ActorId, Clock, IdGen, WorkspaceId};
use serde_json::Value;
use uuid::Uuid;

use crate::chain::{self, ChainHead};
use crate::head::{self, AppendOptions, HeadTracker, PendingHead};
use crate::payloads::{
    AuditChainCreated, AuditCheckpointSigned, AuditCheckpointWritten, AuditPayloadPurged,
    CHAIN_FORMAT_VERSION, SigningBasis,
};
use crate::{
    AuditConfig, AuditError, AuditLog, AuditReceipt, AuditTarget, ChainInfo, Checkpoint,
    CheckpointSig, HexDigest, HexKeyId, NewAuditEvent, PurgeReason, StoredEntry,
};

/// The in-memory audit log (spec 08 §6.2, §10).
pub struct MemAuditLog {
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    max_payload_size: usize,
    state: Mutex<MemState>,
}

struct MemState {
    chains: BTreeMap<WorkspaceId, MemChain>,
    tracker: HeadTracker,
    /// The daemon actor of each workspace, the header actor of the events the log writes itself.
    daemon_actors: BTreeMap<WorkspaceId, ActorId>,
    /// How many further appends the failure hook makes fail.
    #[cfg(any(test, feature = "test-util"))]
    fail_appends: u32,
}

#[derive(Clone, Debug)]
struct MemChain {
    /// Identity, head and checkpoint position; `info.head` is the chain head.
    info: ChainInfo,
    /// Sorted by seq (the tamper handle may leave gaps or duplicates).
    entries: Vec<StoredEntry>,
    checkpoints: BTreeMap<u64, MemCheckpoint>,
}

#[derive(Clone, Debug)]
struct MemCheckpoint {
    cp: Checkpoint,
    /// The receipt of its `audit.checkpoint_written`.
    written: AuditReceipt,
    /// The receipt of its `audit.checkpoint_signed`, once `set_checkpoint_signature` ran.
    signed: Option<AuditReceipt>,
}

impl MemChain {
    /// The index of the first entry with a seq of at least `seq`.
    fn index_from(&self, seq: u64) -> usize {
        self.entries.partition_point(|e| e.header.seq < seq)
    }

    fn entry(&self, seq: u64) -> Option<&StoredEntry> {
        self.entries
            .get(self.index_from(seq))
            .filter(|e| e.header.seq == seq)
    }

    /// Stores `entry` after every entry whose seq is not higher, so the entries stay sorted even after the tamper
    /// handle moved the head behind stored entries (a normal append lands at the end).
    fn insert_sorted(&mut self, entry: StoredEntry) {
        let i = self
            .entries
            .partition_point(|e| e.header.seq <= entry.header.seq);
        self.entries.insert(i, entry);
    }

    fn entry_mut(&mut self, seq: u64) -> Option<&mut StoredEntry> {
        let i = self.index_from(seq);
        self.entries.get_mut(i).filter(|e| e.header.seq == seq)
    }
}

fn receipt_of(e: &StoredEntry) -> AuditReceipt {
    AuditReceipt {
        chain_id: e.header.chain_id,
        seq: e.header.seq,
        entry_hash: e.header.entry_hash,
        recorded_at_ms: e.header.recorded_at_ms,
    }
}

/// Refuses to store a seq the committed chain already holds, as PostgreSQL's primary key `(chain_id, seq)` does
/// (spec 08 §5.4, §6.1 rule 3). Only a chain head moved back behind stored entries (the tamper handle) gets here;
/// the failed append then rolls back like a unique violation, and a detection it made is queued (spec 08 §6.4).
fn refuse_stored_seqs(
    chain: Option<&MemChain>,
    mut seqs: impl Iterator<Item = u64>,
) -> Result<(), AuditError> {
    match chain {
        Some(c) if seqs.any(|seq| c.entry(seq).is_some()) => Err(AuditError::Storage(
            "audit_events: (chain_id, seq) already exists".into(),
        )),
        _ => Ok(()),
    }
}

/// The receipt of a one-event append to one workspace, which always has exactly one.
fn single(receipts: Vec<AuditReceipt>) -> Result<AuditReceipt, AuditError> {
    receipts
        .first()
        .copied()
        .ok_or_else(|| AuditError::Storage("append returned no receipt".into()))
}

impl MemAuditLog {
    /// An empty log with spec 08 §19's defaults (`audit.max_payload_size` = 16 KiB).
    pub fn new(clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>) -> MemAuditLog {
        MemAuditLog::with_config(clock, ids, &AuditConfig::default())
    }

    /// An empty log that applies `cfg.max_payload_size`.
    pub fn with_config(
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        cfg: &AuditConfig,
    ) -> MemAuditLog {
        MemAuditLog {
            clock,
            ids,
            max_payload_size: usize::try_from(cfg.max_payload_size.bytes()).unwrap_or(usize::MAX),
            state: Mutex::new(MemState {
                chains: BTreeMap::new(),
                tracker: HeadTracker::new(),
                daemon_actors: BTreeMap::new(),
                #[cfg(any(test, feature = "test-util"))]
                fail_appends: 0,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, MemState> {
        // Every change is applied after its last fallible step, so a poisoned lock still holds a consistent state.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the mutex and starts a transaction; the guard lives in the [`MemAuditTx`]. Never hold it across an
    /// `.await`, and call no other method of this log on the same thread while it is open: the mutex is not
    /// reentrant.
    pub fn begin_tx(&self) -> MemAuditTx<'_> {
        MemAuditTx {
            staged: BTreeMap::new(),
            actors: BTreeMap::new(),
            failed: false,
            state: self.lock(),
            log: self,
        }
    }

    /// The tracker this log appends through (clones share its state): the daemon hands it to the runtime's
    /// `AuditIntegrity` port, and `hold(ws)` is the audit integrity hold (spec 08 §6.4).
    pub fn head_tracker(&self) -> HeadTracker {
        self.lock().tracker.clone()
    }

    /// Records the workspace's daemon actor (spec 13 `actors`), the header actor of the events this log writes
    /// itself: `audit.chain_created`, `audit.checkpoint_written`, `audit.checkpoint_signed` and a detection's
    /// `audit.head_mismatch`. Without it those headers carry no actor.
    pub fn set_daemon_actor(&self, ws: WorkspaceId, actor: ActorId) {
        self.lock().daemon_actors.insert(ws, actor);
    }

    fn put_checkpoint_now(&self, cp: &Checkpoint) -> Result<AuditReceipt, AuditError> {
        let ws = cp.workspace_id;
        let mut tx = self.begin_tx();
        let chain = tx
            .state
            .chains
            .get(&ws)
            .ok_or(AuditError::ChainNotFound(ws))?;
        let conflict = AuditError::CheckpointConflict {
            chain_id: cp.chain_id,
            no: cp.checkpoint_no,
        };
        if chain.info.chain_id != cp.chain_id {
            return Err(AuditError::Storage(
                "audit_checkpoints: chain_id is not the workspace's chain".into(),
            ));
        }
        if let Some(existing) = chain.checkpoints.get(&cp.checkpoint_no) {
            return if same_checkpoint(&existing.cp, cp) {
                Ok(existing.written)
            } else {
                Err(conflict)
            };
        }
        checkpoint_rules(chain, cp)?;
        let digest = cp
            .digest()
            .map_err(|_| AuditError::PayloadNotCanonical("checkpoint encoding"))?;
        let event = AuditCheckpointWritten {
            checkpoint_no: cp.checkpoint_no,
            seq: cp.seq,
            entry_hash: HexDigest(cp.entry_hash),
            digest: HexDigest(digest),
            signed: cp.signature.is_some(),
            key_id: cp.signature.map(|s| HexKeyId(s.key_id)),
        };
        let actor = tx.daemon_actor(ws);
        let receipt = single(tx.append(
            AuditTarget::Workspace(ws),
            vec![NewAuditEvent {
                event: event.into(),
                run_id: None,
                actor_id: actor,
            }],
        )?)?;
        if let Some(chain) = tx.state.chains.get_mut(&ws) {
            chain.checkpoints.insert(
                cp.checkpoint_no,
                MemCheckpoint {
                    cp: cp.clone(),
                    written: receipt,
                    signed: None,
                },
            );
            chain.info.last_checkpoint_no = cp.checkpoint_no;
            chain.info.last_checkpoint_seq = cp.seq;
            chain.info.last_checkpoint_at_ms = Some(cp.created_at_ms);
        }
        tx.commit();
        Ok(receipt)
    }

    fn sign_checkpoint_now(
        &self,
        chain_id: Uuid,
        no: u64,
        sig: &CheckpointSig,
    ) -> Result<AuditReceipt, AuditError> {
        let conflict = || AuditError::CheckpointConflict { chain_id, no };
        let mut tx = self.begin_tx();
        let (ws, existing) = tx
            .state
            .chains
            .iter()
            .find(|(_, c)| c.info.chain_id == chain_id)
            .and_then(|(ws, c)| c.checkpoints.get(&no).map(|m| (*ws, m)))
            .ok_or_else(conflict)?;
        match (&existing.cp.signature, existing.signed) {
            (Some(stored), Some(receipt)) if stored == sig => return Ok(receipt),
            (Some(_), _) => return Err(conflict()),
            (None, _) => {}
        }
        // The trait passes no signing basis (spec 08 §10); only `process_memory` can apply before m4-telemetry.
        let event = AuditCheckpointSigned {
            checkpoint_no: no,
            key_id: HexKeyId(sig.key_id),
            deferred_ms: u64::try_from(sig.signed_at_ms.saturating_sub(existing.cp.created_at_ms))
                .unwrap_or(0),
            basis: SigningBasis::ProcessMemory,
        };
        let actor = tx.daemon_actor(ws);
        let receipt = single(tx.append(
            AuditTarget::Workspace(ws),
            vec![NewAuditEvent {
                event: event.into(),
                run_id: None,
                actor_id: actor,
            }],
        )?)?;
        if let Some(m) = tx
            .state
            .chains
            .get_mut(&ws)
            .and_then(|c| c.checkpoints.get_mut(&no))
        {
            m.cp.signature = Some(*sig);
            m.signed = Some(receipt);
        }
        tx.commit();
        Ok(receipt)
    }

    fn purge_now(
        &self,
        ws: WorkspaceId,
        target_seq: u64,
        redacted: Value,
        reason: PurgeReason,
        scan_id: Option<Uuid>,
        by: ActorId,
    ) -> Result<AuditReceipt, AuditError> {
        let mut tx = self.begin_tx();
        let chain = tx
            .state
            .chains
            .get(&ws)
            .ok_or(AuditError::ChainNotFound(ws))?;
        // Step 0: a repeat of the same (target_seq, scan_id) returns the existing record.
        if let Some(scan) = scan_id
            && let Some(existing) = find_purge_record(chain, target_seq, scan)
        {
            return Ok(existing);
        }
        // The guard trigger of spec 13 accepts a purged payload only with "_purged": true (spec 08 §5.4).
        if redacted.get("_purged") != Some(&Value::Bool(true)) {
            return Err(AuditError::PayloadNotCanonical(
                "purge: the redacted payload carries \"_purged\": true",
            ));
        }
        // Step 1: the current payload must still hash to its record. A target that is gone is refused the same
        // way: its row was removed behind the log's back.
        let tampered = AuditError::PayloadAlreadyTampered(target_seq);
        let target = chain.entry(target_seq).ok_or(tampered)?;
        let current = chain::payload_hash(
            &target.header.event_type,
            target.payload_version,
            &target.payload,
        )
        .map_err(|_| AuditError::PayloadAlreadyTampered(target_seq))?;
        let expected = match target.purge_seq {
            None => target.header.payload_hash,
            Some(p) => recorded_redaction(chain, p, target_seq)
                .ok_or(AuditError::PayloadAlreadyTampered(target_seq))?,
        };
        if current != expected {
            return Err(AuditError::PayloadAlreadyTampered(target_seq));
        }
        // Step 2: the purge record.
        let redacted_hash =
            chain::payload_hash(&target.header.event_type, target.payload_version, &redacted)?;
        let event = AuditPayloadPurged {
            target_seq,
            target_payload_hash: HexDigest(target.header.payload_hash),
            prior_purge_seq: target.purge_seq,
            redacted_payload_hash: HexDigest(redacted_hash),
            reason,
            scan_id,
        };
        let now_ms = self.clock.now_ms();
        let receipt = single(tx.append(
            AuditTarget::Workspace(ws),
            vec![NewAuditEvent {
                event: event.into(),
                run_id: None,
                actor_id: Some(by),
            }],
        )?)?;
        // Step 3: the five purge columns together.
        if let Some(target) = tx
            .state
            .chains
            .get_mut(&ws)
            .and_then(|c| c.entry_mut(target_seq))
        {
            target.payload = redacted;
            target.purged_at_ms = Some(now_ms);
            target.purge_seq = Some(receipt.seq);
            target.purge_reason = Some(reason);
            target.purged_by_actor_id = Some(by);
        }
        tx.commit();
        Ok(receipt)
    }
}

/// Equal checkpoint content; a re-put without a signature also matches a checkpoint signed since.
fn same_checkpoint(stored: &Checkpoint, cp: &Checkpoint) -> bool {
    let unsigned = |c: &Checkpoint| Checkpoint {
        signature: None,
        ..c.clone()
    };
    unsigned(stored) == unsigned(cp) && (cp.signature.is_none() || cp.signature == stored.signature)
}

/// The rules spec 13 puts on a new `audit_checkpoints` row and on `audit_chains`' checkpoint position.
fn checkpoint_rules(chain: &MemChain, cp: &Checkpoint) -> Result<(), AuditError> {
    let fail = |rule: &str| Err(AuditError::Storage(rule.to_owned()));
    if cp.checkpoint_no == 0 {
        return fail("audit_checkpoints: checkpoint_no >= 1");
    }
    if (cp.checkpoint_no == 1) != cp.prev_digest.is_none() {
        return fail("audit_checkpoints: prev_digest is absent exactly for checkpoint 1");
    }
    if !chain
        .entry(cp.seq)
        .is_some_and(|e| e.header.entry_hash == cp.entry_hash)
    {
        return fail("audit_checkpoints: (seq, entry_hash) names no stored entry");
    }
    if cp.checkpoint_no <= chain.info.last_checkpoint_no || cp.seq < chain.info.last_checkpoint_seq
    {
        return fail("audit_chains: checkpoint position may only advance");
    }
    Ok(())
}

/// The receipt of the `audit.payload_purged` record of `(target_seq, scan_id)`, if the chain holds one.
fn find_purge_record(chain: &MemChain, target_seq: u64, scan_id: Uuid) -> Option<AuditReceipt> {
    chain
        .entries
        .iter()
        .filter(|e| e.header.event_type == "audit.payload_purged")
        .find(|e| {
            serde_json::from_value::<AuditPayloadPurged>(e.payload.clone())
                .is_ok_and(|p| p.target_seq == target_seq && p.scan_id == Some(scan_id))
        })
        .map(receipt_of)
}

/// The `redacted_payload_hash` of the purge record at `purge_seq`, if it is a purge record of `target_seq`.
fn recorded_redaction(chain: &MemChain, purge_seq: u64, target_seq: u64) -> Option<[u8; 32]> {
    let record = chain
        .entry(purge_seq)
        .filter(|e| e.header.event_type == "audit.payload_purged")?;
    let p: AuditPayloadPurged = serde_json::from_value(record.payload.clone()).ok()?;
    (p.target_seq == target_seq).then_some(p.redacted_payload_hash.0)
}

impl fmt::Debug for MemAuditLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemAuditLog")
            // `try_lock`, so formatting the log inside a tamper closure cannot deadlock.
            .field(
                "chains",
                &self.state.try_lock().map(|s| s.chains.len()).ok(),
            )
            .field("max_payload_size", &self.max_payload_size)
            .finish_non_exhaustive()
    }
}

/// One chain's changes inside a [`MemAuditTx`], applied at commit.
struct Staged {
    /// The chain itself, when this transaction created it.
    created: Option<ChainInfo>,
    /// The head after the staged entries.
    head: ChainHead,
    entries: Vec<StoredEntry>,
    /// `Some` once the chain was checked against the tracker (the first append in this transaction).
    pending: Option<PendingHead>,
}

/// A transaction over a [`MemAuditLog`] (spec 08 §6.2): it holds the log's mutex until it is committed or dropped.
/// Entries are staged and applied by [`commit`](Self::commit); dropping the transaction discards them and drops
/// their [`PendingHead`]s, which leaves the tracker's expected heads unchanged (spec 08 §6.4 rule 1).
///
/// After any failed call the transaction is failed: later calls fail and `commit()` applies nothing, so a caller
/// that forgets to roll back cannot commit half of its events.
pub struct MemAuditTx<'a> {
    // Dropped before the guard below, so a dropped transaction's pending heads are reported while the lock is
    // still held.
    staged: BTreeMap<WorkspaceId, Staged>,
    actors: BTreeMap<WorkspaceId, ActorId>,
    failed: bool,
    state: MutexGuard<'a, MemState>,
    log: &'a MemAuditLog,
}

impl MemAuditTx<'_> {
    /// Like `append_in_tx` (spec 08 §6.1 rule 4): seals the events in order onto each target chain (every chain in
    /// ascending `chain_id` for [`AuditTarget::AllWorkspaces`]), keeps each chain's [`PendingHead`], and returns one
    /// receipt per requested event and chain. A detection's `audit.head_mismatch` is sealed first and has no
    /// receipt. Fails with `ChainNotFound` for a workspace without a chain, with [`AuditError::IntegrityHold`]
    /// for an `Effect` `tool_call.executing` under a detection or the hold (spec 08 §6.4 rule 3), and with
    /// `Storage` when a seq it would write is already stored (a head moved back; PostgreSQL's primary key
    /// `(chain_id, seq)` refuses the same insert).
    ///
    /// `AllWorkspaces` with no chain at all appends nothing and returns no receipt: the caller keeps such a `sys`
    /// event queued until the first chain exists (spec 08 §3.2).
    pub fn append(
        &mut self,
        target: AuditTarget,
        events: Vec<NewAuditEvent>,
    ) -> Result<Vec<AuditReceipt>, AuditError> {
        let result = self.append_inner(target, &events);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn append_inner(
        &mut self,
        target: AuditTarget,
        events: &[NewAuditEvent],
    ) -> Result<Vec<AuditReceipt>, AuditError> {
        if self.failed {
            return Err(AuditError::Storage(
                "audit transaction already failed".into(),
            ));
        }
        if events.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(any(test, feature = "test-util"))]
        if self.state.fail_appends > 0 {
            self.state.fail_appends -= 1;
            return Err(AuditError::Storage("injected append failure".into()));
        }
        let now_ms = self.log.clock.now_ms();
        match target {
            AuditTarget::Workspace(ws) => self.append_chain(ws, events, now_ms),
            AuditTarget::AllWorkspaces => {
                let mut chains: Vec<(Uuid, WorkspaceId)> = self
                    .state
                    .chains
                    .iter()
                    .map(|(ws, c)| (c.info.chain_id, *ws))
                    .chain(
                        self.staged
                            .iter()
                            .filter_map(|(ws, s)| s.created.as_ref().map(|i| (i.chain_id, *ws))),
                    )
                    .collect();
                chains.sort_unstable();
                let mut receipts = Vec::with_capacity(chains.len() * events.len());
                for (_, ws) in chains {
                    receipts.extend(self.append_chain(ws, events, now_ms)?);
                }
                Ok(receipts)
            }
        }
    }

    fn append_chain(
        &mut self,
        ws: WorkspaceId,
        events: &[NewAuditEvent],
        now_ms: i64,
    ) -> Result<Vec<AuditReceipt>, AuditError> {
        let tracker = self.state.tracker.clone();
        let max_payload_size = self.log.max_payload_size;
        // A later append to a chain this transaction already checked continues on the staged head.
        if let Some(st) = self.staged.get_mut(&ws)
            && let Some(pending) = st.pending.as_mut()
        {
            if events.iter().any(head::is_effect_marker) && tracker.hold(ws) {
                return Err(AuditError::IntegrityHold);
            }
            let chain_id = st.head.chain_id;
            let mut h = st.head;
            let mut sealed = Vec::with_capacity(events.len());
            for ev in events {
                let e = head::seal_checked(&h, ev, now_ms, max_payload_size)?;
                h = chain::advance(&h, &e);
                sealed.push(e);
            }
            refuse_stored_seqs(self.state.chains.get(&ws), sealed.iter().map(|e| e.seq))?;
            let receipts = sealed.iter().map(|e| e.receipt(chain_id)).collect();
            st.entries
                .extend(sealed.into_iter().map(|e| e.into_stored(chain_id)));
            st.head = h;
            pending.reseal(&h);
            return Ok(receipts);
        }
        let db_head = match self.staged.get(&ws) {
            Some(st) => st.head,
            None => self
                .state
                .chains
                .get(&ws)
                .map(|c| c.info.head)
                .ok_or(AuditError::ChainNotFound(ws))?,
        };
        let opts = AppendOptions {
            daemon_actor: self.daemon_actor(ws),
            max_payload_size,
        };
        let prepared = tracker.prepare_append(&db_head, events, now_ms, &opts)?;
        // On a clash `prepared` is dropped here, and with it its PendingHead.
        refuse_stored_seqs(
            self.state.chains.get(&ws),
            prepared.entries.iter().map(|e| e.seq),
        )?;
        let chain_id = db_head.chain_id;
        let receipts = prepared.entries[prepared.requested_from..]
            .iter()
            .map(|e| e.receipt(chain_id))
            .collect();
        let st = self.staged.entry(ws).or_insert(Staged {
            created: None,
            head: db_head,
            entries: Vec::new(),
            pending: None,
        });
        st.entries.extend(
            prepared
                .entries
                .into_iter()
                .map(|e| e.into_stored(chain_id)),
        );
        st.head = prepared.head;
        st.pending = Some(prepared.pending);
        Ok(receipts)
    }

    /// The workspace's daemon actor: one set in this transaction, else the log's.
    fn daemon_actor(&self, ws: WorkspaceId) -> Option<ActorId> {
        self.actors
            .get(&ws)
            .or_else(|| self.state.daemon_actors.get(&ws))
            .copied()
    }

    /// Creates the workspace's chain inside this transaction, with `audit.chain_created` as seq 1, or returns its
    /// head (spec 08 §6.1 rule 5; spec 13 `bootstrap_workspace` creates it with the workspace). Idempotent.
    pub fn ensure_chain(&mut self, ws: WorkspaceId) -> Result<ChainHead, AuditError> {
        if self.failed {
            return Err(AuditError::Storage(
                "audit transaction already failed".into(),
            ));
        }
        if let Ok(head) = self.head(ws) {
            return Ok(head);
        }
        let chain_id = self.log.ids.new_id();
        let created_at_ms = self.log.clock.now_ms();
        let genesis = chain::genesis_hash(chain_id, ws, created_at_ms);
        let head0 = ChainHead {
            chain_id,
            workspace_id: ws,
            seq: 0,
            hash: genesis,
            recorded_at_ms: created_at_ms,
        };
        self.state.tracker.seed(&head0, None);
        self.staged.insert(
            ws,
            Staged {
                created: Some(ChainInfo {
                    chain_id,
                    workspace_id: ws,
                    genesis_hash: genesis,
                    created_at_ms,
                    head: head0,
                    last_checkpoint_no: 0,
                    last_checkpoint_seq: 0,
                    last_checkpoint_at_ms: None,
                }),
                head: head0,
                entries: Vec::new(),
                pending: None,
            },
        );
        let event = NewAuditEvent {
            event: AuditChainCreated {
                chain_id,
                workspace_id: ws,
                format_version: CHAIN_FORMAT_VERSION,
            }
            .into(),
            run_id: None,
            actor_id: self.daemon_actor(ws),
        };
        self.append(AuditTarget::Workspace(ws), vec![event])?;
        self.head(ws)
    }

    /// The chain head as this transaction sees it (its staged entries included).
    pub fn head(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError> {
        match self.staged.get(&ws) {
            Some(st) => Ok(st.head),
            None => self
                .state
                .chains
                .get(&ws)
                .map(|c| c.info.head)
                .ok_or(AuditError::ChainNotFound(ws)),
        }
    }

    /// Records the workspace's daemon actor with this transaction (see [`MemAuditLog::set_daemon_actor`]); later
    /// appends in the transaction already use it.
    pub fn set_daemon_actor(&mut self, ws: WorkspaceId, actor: ActorId) {
        self.actors.insert(ws, actor);
    }

    /// Applies the staged entries and calls `committed()` on every [`PendingHead`] (spec 08 §6.2). A failed
    /// transaction applies nothing.
    pub fn commit(mut self) {
        // Reported while the lock is still held, so no other transaction sees the applied head before it.
        for pending in self.apply() {
            pending.committed();
        }
    }

    /// Like [`commit`](Self::commit), but hands the [`PendingHead`]s back unreported, so a test can let another
    /// transaction take the lock before `committed()` runs (spec 08 §6.4 rule 1, the commit-report race). Dropping
    /// them unreported after the entries were applied makes the next append report a false mismatch.
    #[cfg(any(test, feature = "test-util"))]
    pub fn commit_deferred(mut self) -> Vec<PendingHead> {
        self.apply()
    }

    fn apply(&mut self) -> Vec<PendingHead> {
        if self.failed {
            return Vec::new();
        }
        let actors = std::mem::take(&mut self.actors);
        let staged = std::mem::take(&mut self.staged);
        self.state.daemon_actors.extend(actors);
        let mut pendings = Vec::with_capacity(staged.len());
        for (ws, st) in staged {
            if let Some(info) = st.created {
                self.state.chains.insert(
                    ws,
                    MemChain {
                        info,
                        entries: Vec::new(),
                        checkpoints: BTreeMap::new(),
                    },
                );
            }
            if let Some(chain) = self.state.chains.get_mut(&ws) {
                for entry in st.entries {
                    chain.insert_sorted(entry);
                }
                chain.info.head = st.head;
            }
            pendings.extend(st.pending);
        }
        pendings
    }
}

impl fmt::Debug for MemAuditTx<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemAuditTx")
            .field("chains_written", &self.staged.len())
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl AuditLog for MemAuditLog {
    async fn append(
        &self,
        target: AuditTarget,
        events: Vec<NewAuditEvent>,
    ) -> Result<Vec<AuditReceipt>, AuditError> {
        let mut tx = self.begin_tx();
        let receipts = tx.append(target, events)?;
        tx.commit();
        Ok(receipts)
    }

    async fn ensure_chain(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError> {
        let mut tx = self.begin_tx();
        let head = tx.ensure_chain(ws)?;
        tx.commit();
        Ok(head)
    }

    async fn head(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError> {
        self.lock()
            .chains
            .get(&ws)
            .map(|c| c.info.head)
            .ok_or(AuditError::ChainNotFound(ws))
    }

    async fn chain(&self, ws: WorkspaceId) -> Result<ChainInfo, AuditError> {
        self.lock()
            .chains
            .get(&ws)
            .map(|c| c.info)
            .ok_or(AuditError::ChainNotFound(ws))
    }

    async fn read_range(
        &self,
        ws: WorkspaceId,
        from_seq: u64,
        limit: u32,
    ) -> Result<Vec<StoredEntry>, AuditError> {
        let s = self.lock();
        let chain = s.chains.get(&ws).ok_or(AuditError::ChainNotFound(ws))?;
        let start = chain.index_from(from_seq);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(chain.entries[start..].iter().take(limit).cloned().collect())
    }

    async fn put_checkpoint(&self, cp: &Checkpoint) -> Result<AuditReceipt, AuditError> {
        self.put_checkpoint_now(cp)
    }

    async fn set_checkpoint_signature(
        &self,
        chain_id: Uuid,
        no: u64,
        sig: &CheckpointSig,
    ) -> Result<AuditReceipt, AuditError> {
        self.sign_checkpoint_now(chain_id, no, sig)
    }

    async fn checkpoints(
        &self,
        ws: WorkspaceId,
        from_no: u64,
    ) -> Result<Vec<Checkpoint>, AuditError> {
        let s = self.lock();
        let chain = s.chains.get(&ws).ok_or(AuditError::ChainNotFound(ws))?;
        Ok(chain
            .checkpoints
            .range(from_no..)
            .map(|(_, m)| m.cp.clone())
            .collect())
    }

    async fn purge_payload(
        &self,
        ws: WorkspaceId,
        target_seq: u64,
        redacted: Value,
        reason: PurgeReason,
        scan_id: Option<Uuid>,
        by: ActorId,
    ) -> Result<AuditReceipt, AuditError> {
        self.purge_now(ws, target_seq, redacted, reason, scan_id, by)
    }

    async fn workspaces(&self) -> Result<Vec<WorkspaceId>, AuditError> {
        Ok(self.lock().chains.keys().copied().collect())
    }
}

#[cfg(any(test, feature = "test-util"))]
mod test_util;

#[cfg(any(test, feature = "test-util"))]
pub use test_util::MemTamper;

#[cfg(test)]
mod tests;
