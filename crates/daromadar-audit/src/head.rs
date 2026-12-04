//! Head tracking (spec 08 §6.4): detects foreign appends to a workspace chain and holds the workspace's `Effect`
//! tools until the owner acknowledges.
//!
//! Only the daemon appends audit events. The [`HeadTracker`] keeps, per chain, the expected head: the `(seq,
//! entry_hash)` this process last committed or adopted. Every append compares the locked chain head with it, and a
//! difference is a detection: `audit.head_mismatch` is appended before the requested events and the workspace
//! enters the audit integrity hold. Three rules keep a detection from being lost or invented:
//!
//! 1. The expected head changes only after commit ([`PendingHead::committed`]); a dropped [`PendingHead`] changes
//!    nothing. A head found in the database equal to the in-flight head was committed, so [`HeadTracker::check`]
//!    promotes it first; a late `committed()` or drop of an older ticket is then a no-op.
//! 2. The hold starts at detection, in memory, before commit, and stays on. A detecting [`PendingHead`] dropped
//!    without commit keeps its detection for [`HeadTracker::drain_detections`], so the daemon appends it alone.
//! 3. No `Effect` `tool_call.executing` marker commits under a detection or the hold:
//!    [`HeadTracker::prepare_append`] refuses it with [`AuditError::IntegrityHold`].
//!
//! [`HeadTracker::prepare_append`] is the per-chain step that both `MemAuditLog` and `daromadar-store-pg`'s
//! `append_in_tx` run under the chain-head lock (spec 08 §6.1 rule 4), so the two stores apply these rules alike.
//!
//! By milestone (spec 08 §6.4): `HeadTracker::acknowledge` and `AckError` arrive with `m4-telemetry`, together with
//! `daromadar audit acknowledge`. Until then nothing clears a hold once it is set, so `Effect` calls stay denied on
//! that chain (fail closed); the hold survives a restart because [`HeadTracker::seed`] reads it from the chain.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use daromadar_types::{ActorId, ToolClass, WorkspaceId};

use crate::chain::{self, ChainHead, SealedEntry};
use crate::payloads::AuditHeadMismatch;
use crate::{AuditError, AuditEvent, HexDigest, NewAuditEvent, StoredEntry, payload};

/// A detected difference between the expected chain head and the head found in the store (the payload fields of
/// `audit.head_mismatch`, spec 08 §4.11).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub expected_seq: u64,
    pub expected_hash: [u8; 32],
    pub found_seq: u64,
    pub found_hash: [u8; 32],
}

impl Mismatch {
    /// `true` for a detection (`expected_* ≠ found_*`), `false` for an owner's acknowledgement, whose `expected_*`
    /// equal its `found_*` (spec 08 §4.11).
    pub fn is_detection(&self) -> bool {
        (self.expected_seq, self.expected_hash) != (self.found_seq, self.found_hash)
    }

    /// The `audit.head_mismatch` payload of this mismatch.
    pub fn to_payload(&self) -> AuditHeadMismatch {
        AuditHeadMismatch {
            expected_seq: self.expected_seq,
            expected_hash: HexDigest(self.expected_hash),
            found_seq: self.found_seq,
            found_hash: HexDigest(self.found_hash),
        }
    }

    /// The mismatch an `audit.head_mismatch` payload records (to seed a tracker from the chain).
    pub fn from_payload(p: &AuditHeadMismatch) -> Mismatch {
        Mismatch {
            expected_seq: p.expected_seq,
            expected_hash: p.expected_hash.0,
            found_seq: p.found_seq,
            found_hash: p.found_hash.0,
        }
    }

    /// The mismatch a stored `audit.head_mismatch` entry records, to seed a tracker from the chain's latest one at
    /// startup (spec 08 §6.4); `None` for any other event type. A payload that does not parse counts as a
    /// detection, so a damaged record holds the workspace (fail closed).
    pub fn from_entry(e: &StoredEntry) -> Option<Mismatch> {
        if e.header.event_type != "audit.head_mismatch" {
            return None;
        }
        Some(
            serde_json::from_value::<AuditHeadMismatch>(e.payload.clone())
                .map(|p| Mismatch::from_payload(&p))
                .unwrap_or(Mismatch {
                    expected_seq: e.header.seq,
                    expected_hash: [0; 32],
                    found_seq: e.header.seq,
                    found_hash: e.header.entry_hash,
                }),
        )
    }

    /// The detection event: `audit.head_mismatch` with no run and the workspace's daemon actor in the header
    /// (spec 08 §4.11).
    pub fn event(&self, daemon_actor: Option<ActorId>) -> NewAuditEvent {
        NewAuditEvent {
            event: AuditEvent::AuditHeadMismatch(self.to_payload()),
            run_id: None,
            actor_id: daemon_actor,
        }
    }
}

/// The result of comparing a store head with the expected head.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HeadCheck {
    Match,
    Mismatch(Mismatch),
}

/// The per-chain tracking state.
#[derive(Clone, Debug, Default)]
struct ChainTrack {
    /// The head this process last committed or adopted; `None` before the chain was seeded or first seen.
    expected: Option<ChainHead>,
    /// The head sealed by the transaction that holds the chain lock, with its ticket.
    in_flight: Option<(u64, ChainHead)>,
    /// The audit integrity hold.
    hold: bool,
}

#[derive(Debug, Default)]
struct TrackerState {
    chains: BTreeMap<WorkspaceId, ChainTrack>,
    /// Detections of dropped, uncommitted detecting transactions, oldest first (rule 2).
    detections: Vec<(WorkspaceId, Mismatch)>,
    next_ticket: u64,
}

type Shared = Arc<Mutex<TrackerState>>;

fn lock(state: &Shared) -> MutexGuard<'_, TrackerState> {
    // Every update leaves the state consistent before it can panic, so a poisoned lock is still usable.
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether two heads name the same entry (`recorded_at_ms` is not compared: it is covered by the entry hash).
fn same_entry(a: &ChainHead, b: &ChainHead) -> bool {
    (a.seq, a.hash) == (b.seq, b.hash)
}

/// The expected heads, in-flight heads and holds of every chain this process appends to (spec 08 §6.4). Cheap to
/// clone: clones share one state, so the daemon hands one tracker to the stores and to the runtime's
/// `AuditIntegrity` port. Its lock is held only inside one method call, never across an `.await`.
#[derive(Clone, Default)]
pub struct HeadTracker {
    state: Shared,
}

impl fmt::Debug for HeadTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = lock(&self.state);
        f.debug_struct("HeadTracker")
            .field("chains", &s.chains.len())
            .field("pending_detections", &s.detections.len())
            .finish()
    }
}

/// The options of one append that depend on the store, not on the events.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AppendOptions {
    /// The workspace's daemon actor (spec 13 `actors`), the header actor of a detection.
    pub daemon_actor: Option<ActorId>,
    /// `audit.max_payload_size` in bytes (spec 08 §3.3 rule 5).
    pub max_payload_size: usize,
}

/// One chain's part of an append, sealed under the chain-head lock by [`HeadTracker::prepare_append`].
#[derive(Debug)]
pub struct PreparedAppend {
    /// The entries to store, in order: the detection first when one was prepended, then the requested events.
    pub entries: Vec<SealedEntry>,
    /// The chain head after the last entry.
    pub head: ChainHead,
    /// The index in `entries` of the first requested event (1 when a detection was prepended, else 0).
    pub requested_from: usize,
    /// Report it with [`PendingHead::committed`] after the commit; drop it on rollback.
    pub pending: PendingHead,
}

impl HeadTracker {
    /// A tracker that knows no chain yet.
    pub fn new() -> HeadTracker {
        HeadTracker::default()
    }

    /// Startup: the expected head of `head`'s chain, and the hold from the chain's latest `audit.head_mismatch`
    /// (on when it is a detection; `None` when the chain has none). Any in-flight head is forgotten. Seeding never
    /// clears a hold that is already on: only the owner's acknowledgement does (from `m4-telemetry`).
    pub fn seed(&self, head: &ChainHead, latest_head_mismatch: Option<&Mismatch>) {
        let mut s = lock(&self.state);
        let track = s.chains.entry(head.workspace_id).or_default();
        track.expected = Some(*head);
        track.in_flight = None;
        if latest_head_mismatch.is_some_and(Mismatch::is_detection) {
            track.hold = true;
        }
    }

    /// Under the chain-head lock: promotes an in-flight head equal to `db_head` (rule 1), then compares the
    /// expected head with `db_head`. A chain the tracker has never seen is adopted as it is (the daemon seeds every
    /// chain at startup and creates later ones itself).
    pub fn check(&self, ws: WorkspaceId, db_head: &ChainHead) -> HeadCheck {
        let mut s = lock(&self.state);
        let track = s.chains.entry(ws).or_default();
        if let Some((_, in_flight)) = track.in_flight
            && same_entry(&in_flight, db_head)
        {
            track.expected = Some(in_flight);
            track.in_flight = None;
        }
        match track.expected {
            None => {
                track.expected = Some(*db_head);
                HeadCheck::Match
            }
            Some(expected) if same_entry(&expected, db_head) => HeadCheck::Match,
            Some(expected) => HeadCheck::Mismatch(Mismatch {
                expected_seq: expected.seq,
                expected_hash: expected.hash,
                found_seq: db_head.seq,
                found_hash: db_head.hash,
            }),
        }
    }

    /// Records `sealed` as the chain's in-flight head under a new ticket; with a detection, sets the hold at once
    /// (rule 2).
    pub fn begin(
        &self,
        ws: WorkspaceId,
        sealed: &ChainHead,
        detection: Option<Mismatch>,
    ) -> PendingHead {
        let mut s = lock(&self.state);
        let ticket = s.next_ticket;
        s.next_ticket = s.next_ticket.wrapping_add(1);
        let track = s.chains.entry(ws).or_default();
        track.in_flight = Some((ticket, *sealed));
        if detection.is_some() {
            track.hold = true;
        }
        PendingHead {
            state: Arc::clone(&self.state),
            ws,
            ticket,
            sealed: *sealed,
            detection,
            done: false,
        }
    }

    /// The audit integrity hold of `ws`: true from a detection, committed or pending, until the owner's committed
    /// acknowledgement (spec 08 §6.4). `false` for a chain the tracker does not know.
    pub fn hold(&self, ws: WorkspaceId) -> bool {
        lock(&self.state).chains.get(&ws).is_some_and(|t| t.hold)
    }

    /// The head this process last committed or adopted for `ws`; checkpoints are built from it (spec 08 §7.4 step
    /// 1). `None` for a chain the tracker does not know.
    pub fn expected_head(&self, ws: WorkspaceId) -> Option<ChainHead> {
        lock(&self.state).chains.get(&ws).and_then(|t| t.expected)
    }

    /// The detections of dropped, uncommitted `PendingHead`s (rule 2), oldest first. The daemon drains them and
    /// queues each `audit.head_mismatch` as a standalone `after` append (spec 08 §6.3); the hold stays set.
    pub fn drain_detections(&self) -> Vec<(WorkspaceId, Mismatch)> {
        std::mem::take(&mut lock(&self.state).detections)
    }

    /// One chain's part of an append (spec 08 §6.1 rule 4, §6.4), run under the chain-head lock with the locked
    /// head `db_head` and the store's clock `now_ms`:
    ///
    /// - [`check`](Self::check) against the expected head; on a mismatch `audit.head_mismatch` is sealed first
    ///   (with the daemon actor), unless the first requested event is already that same detection (the standalone
    ///   append of a drained detection);
    /// - a batch that carries an `Effect` `tool_call.executing` is refused with [`AuditError::IntegrityHold`] when
    ///   it detects a mismatch or the hold is already on (rule 3);
    /// - every entry is sealed with [`chain::seal`] and checked against `opts.max_payload_size`;
    /// - the sealed head is recorded as in flight ([`begin`](Self::begin)).
    ///
    /// Whenever this fails after detecting a mismatch, the detection still sets the hold and is kept for
    /// [`drain_detections`](Self::drain_detections), so it reaches the chain in a transaction of its own.
    /// Call it once per chain and transaction; a later append to the same chain in the same transaction seals onto
    /// [`PreparedAppend::head`] and reports the new head with [`PendingHead::reseal`].
    pub fn prepare_append(
        &self,
        db_head: &ChainHead,
        events: &[NewAuditEvent],
        now_ms: i64,
        opts: &AppendOptions,
    ) -> Result<PreparedAppend, AuditError> {
        let ws = db_head.workspace_id;
        let detection = match self.check(ws, db_head) {
            HeadCheck::Match => None,
            HeadCheck::Mismatch(m) => Some(m),
        };
        // A failed transaction that detected a mismatch still records it (rule 2).
        let fail = |err: AuditError| -> AuditError {
            if let Some(d) = detection {
                drop(self.begin(ws, db_head, Some(d)));
            }
            err
        };
        if events.iter().any(is_effect_marker) && (detection.is_some() || self.hold(ws)) {
            return Err(fail(AuditError::IntegrityHold));
        }
        let detection_event = detection
            .filter(|d| !events.first().is_some_and(|e| is_same_detection(e, d)))
            .map(|d| d.event(opts.daemon_actor));
        let requested_from = usize::from(detection_event.is_some());
        let mut head = *db_head;
        let mut entries = Vec::with_capacity(events.len() + requested_from);
        for ev in detection_event.iter().chain(events) {
            let sealed = match seal_checked(&head, ev, now_ms, opts.max_payload_size) {
                Ok(sealed) => sealed,
                Err(err) => return Err(fail(err)),
            };
            head = chain::advance(&head, &sealed);
            entries.push(sealed);
        }
        let pending = self.begin(ws, &head, detection);
        Ok(PreparedAppend {
            entries,
            head,
            requested_from,
            pending,
        })
    }
}

/// [`chain::seal`] plus the configured payload size limit (spec 08 §3.3 rule 5).
pub fn seal_checked(
    head: &ChainHead,
    ev: &NewAuditEvent,
    now_ms: i64,
    max_payload_size: usize,
) -> Result<SealedEntry, AuditError> {
    let sealed = chain::seal(head, ev, now_ms)?;
    payload::check_size(&sealed.payload, max_payload_size)?;
    Ok(sealed)
}

/// `true` for `tool_call.executing` of an `Effect` call, the marker rule 3 refuses under a detection or the hold.
pub fn is_effect_marker(ev: &NewAuditEvent) -> bool {
    matches!(&ev.event, AuditEvent::ToolCallExecuting(p) if p.tool_class == ToolClass::Effect)
}

fn is_same_detection(ev: &NewAuditEvent, d: &Mismatch) -> bool {
    matches!(&ev.event, AuditEvent::AuditHeadMismatch(p) if Mismatch::from_payload(p) == *d)
}

/// The head one transaction sealed for one chain, until the transaction's outcome is known (spec 08 §6.4 rule 1).
/// Call [`committed`](Self::committed) after the commit succeeded; dropping it uncommitted (rollback, commit error,
/// a retry whose events are recomputed) leaves the expected head unchanged and keeps its detection, if any, for
/// [`HeadTracker::drain_detections`].
#[must_use = "call committed() after the commit, or drop it on rollback"]
pub struct PendingHead {
    state: Shared,
    ws: WorkspaceId,
    ticket: u64,
    sealed: ChainHead,
    detection: Option<Mismatch>,
    done: bool,
}

impl PendingHead {
    /// After the commit: the expected head becomes the sealed head. A no-op for a stale ticket, whose head a later
    /// transaction already promoted.
    pub fn committed(mut self) {
        self.done = true;
        let mut s = lock(&self.state);
        if let Some(track) = s.chains.get_mut(&self.ws)
            && track.in_flight.is_some_and(|(t, _)| t == self.ticket)
        {
            track.expected = Some(self.sealed);
            track.in_flight = None;
        }
    }

    /// A later append to the same chain inside the same transaction: the in-flight head becomes `sealed`, under the
    /// same ticket.
    pub fn reseal(&mut self, sealed: &ChainHead) {
        self.sealed = *sealed;
        let mut s = lock(&self.state);
        if let Some(track) = s.chains.get_mut(&self.ws)
            && let Some((t, head)) = track.in_flight.as_mut()
            && *t == self.ticket
        {
            *head = *sealed;
        }
    }

    /// The chain's workspace.
    pub fn workspace_id(&self) -> WorkspaceId {
        self.ws
    }

    /// The sealed head.
    pub fn sealed(&self) -> &ChainHead {
        &self.sealed
    }

    /// The detection this transaction made, if any.
    pub fn detection(&self) -> Option<&Mismatch> {
        self.detection.as_ref()
    }
}

impl Drop for PendingHead {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let mut s = lock(&self.state);
        let current = s
            .chains
            .get_mut(&self.ws)
            .filter(|t| t.in_flight.is_some_and(|(t, _)| t == self.ticket));
        if let Some(track) = current {
            track.in_flight = None;
            // The same detection queued twice (two rolled-back transactions before a drain) is appended once.
            if let Some(d) = self.detection
                && !s.detections.contains(&(self.ws, d))
            {
                s.detections.push((self.ws, d));
            }
        }
    }
}

impl fmt::Debug for PendingHead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingHead")
            .field("ws", &self.ws)
            .field("ticket", &self.ticket)
            .field("sealed", &self.sealed)
            .field("detection", &self.detection)
            .finish()
    }
}

#[cfg(test)]
mod tests;
