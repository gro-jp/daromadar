//! Test-only parts of `MemAuditLog` (`cfg(test)` and feature `test-util`, spec 00 §3.4): the failure hook, the
//! tamper handle and a simulated restart of the head tracker.

use super::*;
use crate::head::Mismatch;

impl MemAuditLog {
    /// The failure hook: the next `n` appends fail with `AuditError::Storage("injected append failure")` and write
    /// nothing. Every call that writes events counts once (`MemAuditTx::append`, and the trait's `append`,
    /// `ensure_chain` of a new chain, `put_checkpoint`, `set_checkpoint_signature` and `purge_payload`). A failed
    /// append fails its transaction, so a `MemControlStore` transition that carries it does not commit (spec 14
    /// SEC-AUD-07). `n = 0` turns the hook off.
    pub fn fail_next_appends(&self, n: u32) {
        self.lock().fail_appends = n;
    }

    /// The tamper handle: edits rows behind the log's back, as a database writer would (spec 08 §10; spec 14
    /// ADV-04a). Nothing it does goes through the head tracker.
    pub fn tamper(&self) -> MemTamper<'_> {
        MemTamper { log: self }
    }

    /// A daemon restart, as far as the audit log sees it: a fresh tracker seeded from every chain's head and latest
    /// `audit.head_mismatch` (spec 08 §6.4 `seed`) replaces the current one, and is returned. Pending detections of
    /// the old tracker are lost, as they would be in a crash.
    pub fn restart_tracker(&self) -> HeadTracker {
        let mut s = self.lock();
        let tracker = HeadTracker::new();
        for chain in s.chains.values() {
            let latest = chain.entries.iter().rev().find_map(Mismatch::from_entry);
            tracker.seed(&chain.info.head, latest.as_ref());
        }
        s.tracker = tracker.clone();
        tracker
    }
}

/// Direct edits of a [`MemAuditLog`]'s rows (spec 08 §10): what the verifier and head-tracking tests need from a
/// writer who bypasses the log. Each method takes the log's mutex for the one edit and returns whether its target
/// existed.
#[derive(Debug)]
pub struct MemTamper<'a> {
    log: &'a MemAuditLog,
}

impl MemTamper<'_> {
    fn with_chain<R>(&self, ws: WorkspaceId, f: impl FnOnce(&mut MemChain) -> R) -> Option<R> {
        self.log.lock().chains.get_mut(&ws).map(f)
    }

    /// Edits any field of entry `seq` (header, payload, purge columns); no hash is recomputed.
    pub fn edit_entry(&self, ws: WorkspaceId, seq: u64, f: impl FnOnce(&mut StoredEntry)) -> bool {
        self.with_chain(ws, |c| c.entry_mut(seq).map(f).is_some())
            .unwrap_or(false)
    }

    /// Deletes entry `seq` (header and payload); the chain head stays.
    pub fn delete_entry(&self, ws: WorkspaceId, seq: u64) -> bool {
        self.with_chain(ws, |c| {
            let i = c.index_from(seq);
            let found = c.entries.get(i).is_some_and(|e| e.header.seq == seq);
            if found {
                c.entries.remove(i);
            }
            found
        })
        .unwrap_or(false)
    }

    /// Inserts `entry` as is, after every entry whose seq is not higher (a duplicate seq goes after the original).
    pub fn insert_entry(&self, ws: WorkspaceId, entry: StoredEntry) -> bool {
        self.with_chain(ws, |c| {
            let i = c
                .entries
                .partition_point(|e| e.header.seq <= entry.header.seq);
            c.entries.insert(i, entry);
        })
        .is_some()
    }

    /// Deletes every entry after `seq`; the chain head stays (edit it with [`Self::edit_chain`]).
    pub fn truncate_after(&self, ws: WorkspaceId, seq: u64) -> bool {
        self.with_chain(ws, |c| {
            let keep = c.entries.partition_point(|e| e.header.seq <= seq);
            c.entries.truncate(keep);
        })
        .is_some()
    }

    /// Edits the chain row: identity, genesis, head and checkpoint position.
    pub fn edit_chain(&self, ws: WorkspaceId, f: impl FnOnce(&mut ChainInfo)) -> bool {
        self.with_chain(ws, |c| f(&mut c.info)).is_some()
    }

    /// A foreign append (spec 08 §6.4): seals `event` onto the stored head with the log's clock and stores it, with
    /// valid hashes, without telling the head tracker.
    pub fn append_foreign(
        &self,
        ws: WorkspaceId,
        event: NewAuditEvent,
    ) -> Result<AuditReceipt, AuditError> {
        let now_ms = self.log.clock.now_ms();
        let mut s = self.log.lock();
        let c = s.chains.get_mut(&ws).ok_or(AuditError::ChainNotFound(ws))?;
        let sealed = chain::seal(&c.info.head, &event, now_ms)?;
        c.info.head = chain::advance(&c.info.head, &sealed);
        let receipt = sealed.receipt(c.info.chain_id);
        c.entries.push(sealed.into_stored(c.info.chain_id));
        Ok(receipt)
    }

    /// A consistent rewrite from `from_seq` on: recomputes the payload hash of every unpurged entry, then each
    /// `prev_hash` and `entry_hash` in storage order, and sets the chain head to the last entry.
    pub fn reseal_from(&self, ws: WorkspaceId, from_seq: u64) -> bool {
        self.with_chain(ws, |c| {
            let mut prev = c.info.genesis_hash;
            for e in &mut c.entries {
                if e.header.seq >= from_seq {
                    if e.purge_seq.is_none()
                        && let Ok(h) =
                            chain::payload_hash(&e.header.event_type, e.payload_version, &e.payload)
                    {
                        e.header.payload_hash = h;
                    }
                    e.header.prev_hash = prev;
                    e.header.entry_hash = chain::entry_hash(&e.header.entry_header());
                }
                prev = e.header.entry_hash;
            }
            if let Some(last) = c.entries.last() {
                c.info.head.seq = last.header.seq;
                c.info.head.hash = last.header.entry_hash;
                c.info.head.recorded_at_ms = last.header.recorded_at_ms;
            }
        })
        .is_some()
    }

    /// Edits checkpoint `no` (its signature included); no event is appended.
    pub fn edit_checkpoint(
        &self,
        ws: WorkspaceId,
        no: u64,
        f: impl FnOnce(&mut Checkpoint),
    ) -> bool {
        self.with_chain(ws, |c| {
            c.checkpoints.get_mut(&no).map(|m| f(&mut m.cp)).is_some()
        })
        .unwrap_or(false)
    }

    /// Deletes checkpoint `no`; the chain's checkpoint position stays.
    pub fn delete_checkpoint(&self, ws: WorkspaceId, no: u64) -> bool {
        self.with_chain(ws, |c| c.checkpoints.remove(&no).is_some())
            .unwrap_or(false)
    }
}
