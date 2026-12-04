//! The hash chain (spec 08 §5.2–§5.3): `payload_hash`, `genesis_hash`, `entry_hash`, [`seal`] and [`advance`].
//!
//! This module is the single implementation of the chain rules: `MemAuditLog` and `daromadar-store-pg` both seal
//! with [`seal`], and the verifier recomputes with [`genesis_hash`], [`payload_hash`] and [`entry_hash`]. Every hash
//! is SHA-256 over a `daromadar_types::canon` encoding (spec 00 §10) under its own domain, so an entry hash never
//! collides with a payload hash or a checkpoint digest. The tag tables are frozen; a change of any field needs a
//! `.v2` domain (spec 00 §10.4).

use daromadar_types::canon::{self, CanonError, Encoder, Value};
use daromadar_types::{ActorId, RunId, WorkspaceId};
use uuid::Uuid;

use crate::{AuditError, AuditReceipt, NewAuditEvent, SealedEntryHeader, StoredEntry, payload};

/// The canon domain of `payload_hash` (spec 08 §5.1).
pub const PAYLOAD_DOMAIN: &str = "daromadar.audit.payload.v1";
/// The canon domain of `genesis_hash` (spec 08 §5.1).
pub const GENESIS_DOMAIN: &str = "daromadar.audit.genesis.v1";
/// The canon domain of `entry_hash` (spec 08 §5.1).
pub const ENTRY_DOMAIN: &str = "daromadar.audit.entry.v1";

/// The head of one workspace chain: the last committed entry, or the genesis state (`seq = 0`, `hash =
/// genesis_hash`, `recorded_at_ms` = the chain's `created_at_ms`) before the first append (spec 13 `audit_chains`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ChainHead {
    pub chain_id: Uuid,
    pub workspace_id: WorkspaceId,
    pub seq: u64,
    pub hash: [u8; 32],
    pub recorded_at_ms: i64,
}

/// The fields `entry_hash` covers (spec 08 §5.3), borrowed from wherever the entry lives.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EntryHeader<'a> {
    pub chain_id: Uuid,
    pub seq: u64,
    pub recorded_at_ms: i64,
    pub event_type: &'a str,
    pub run_id: Option<RunId>,
    pub actor_id: Option<ActorId>,
    pub payload_hash: [u8; 32],
    pub prev_hash: [u8; 32],
}

/// One entry sealed onto a chain head by [`seal`]: the header, the stored payload and the hashes (spec 08 §5.3).
#[derive(Clone, Debug, PartialEq)]
pub struct SealedEntry {
    pub seq: u64,
    pub recorded_at_ms: i64,
    pub event_type: &'static str,
    pub run_id: Option<RunId>,
    pub actor_id: Option<ActorId>,
    pub payload_version: u16,
    /// The payload JSON object as stored and hashed ([`crate::AuditEvent::payload_json`]).
    pub payload: serde_json::Value,
    pub payload_hash: [u8; 32],
    pub prev_hash: [u8; 32],
    pub entry_hash: [u8; 32],
}

impl SealedEntry {
    /// The stored header of this entry on chain `chain_id`.
    pub fn header(&self, chain_id: Uuid) -> SealedEntryHeader {
        SealedEntryHeader {
            chain_id,
            seq: self.seq,
            recorded_at_ms: self.recorded_at_ms,
            event_type: self.event_type.to_owned(),
            run_id: self.run_id,
            actor_id: self.actor_id,
            payload_hash: self.payload_hash,
            prev_hash: self.prev_hash,
            entry_hash: self.entry_hash,
        }
    }

    /// Where this entry lands on chain `chain_id`.
    pub fn receipt(&self, chain_id: Uuid) -> AuditReceipt {
        AuditReceipt {
            chain_id,
            seq: self.seq,
            entry_hash: self.entry_hash,
            recorded_at_ms: self.recorded_at_ms,
        }
    }

    /// The entry as `read_range` returns it right after the append: not purged.
    pub fn into_stored(self, chain_id: Uuid) -> StoredEntry {
        StoredEntry {
            header: self.header(chain_id),
            payload_version: self.payload_version,
            payload: self.payload,
            purged_at_ms: None,
            purge_seq: None,
            purge_reason: None,
            purged_by_actor_id: None,
        }
    }
}

impl SealedEntryHeader {
    /// The fields of this stored header that `entry_hash` covers.
    pub fn entry_header(&self) -> EntryHeader<'_> {
        EntryHeader {
            chain_id: self.chain_id,
            seq: self.seq,
            recorded_at_ms: self.recorded_at_ms,
            event_type: &self.event_type,
            run_id: self.run_id,
            actor_id: self.actor_id,
            payload_hash: self.payload_hash,
            prev_hash: self.prev_hash,
        }
    }
}

/// `SHA-256` of the canon encoding `{1 Str event_type, 2 U32 version, 3 Json payload}` under [`PAYLOAD_DOMAIN`]
/// (spec 08 §5.2). Runs [`payload::validate`] first, so a float anywhere in the payload is
/// `PayloadNotCanonical("float")` (vector A10) and `jv`'s float tag never occurs in an audit hash. Key order does
/// not matter: `jv` sorts object keys, so a payload read back from JSONB re-hashes to the same value.
pub fn payload_hash(
    event_type: &str,
    version: u16,
    payload: &serde_json::Value,
) -> Result<[u8; 32], AuditError> {
    payload::validate(payload)?;
    let encode = || -> Result<Vec<u8>, CanonError> {
        let mut e = Encoder::new(PAYLOAD_DOMAIN)?;
        e.field(1, Value::Str(event_type))?
            .field(2, Value::U32(u32::from(version)))?
            .field(3, Value::Json(payload))?;
        Ok(e.finish())
    };
    match encode() {
        Ok(bytes) => Ok(canon::sha256(&bytes)),
        Err(CanonError::TooLarge) => {
            Err(AuditError::PayloadTooLarge(payload::canonical_len(payload)))
        }
        Err(_) => Err(AuditError::PayloadNotCanonical("canon encoding")),
    }
}

/// `SHA-256` of `{1 Uuid chain_id, 2 Uuid workspace_id, 3 I64 created_at_ms}` under [`GENESIS_DOMAIN`] (spec 08
/// §5.3, vector A1): the `prev_hash` of seq 1.
pub fn genesis_hash(chain_id: Uuid, ws: WorkspaceId, created_at_ms: i64) -> [u8; 32] {
    let mut row = CanonRow::new(GENESIS_DOMAIN);
    row.field(1, chain_id.as_bytes());
    row.field(2, ws.as_uuid().as_bytes());
    row.field(3, &created_at_ms.to_be_bytes());
    row.digest()
}

/// `SHA-256` of `{1 Uuid chain_id, 2 U64 seq, 3 I64 recorded_at_ms, 4 Str event_type, 5 Uuid run_id?, 6 Uuid
/// actor_id?, 7 Digest payload_hash, 8 Digest prev_hash}` under [`ENTRY_DOMAIN`] (spec 08 §5.3, vectors A3, A5,
/// A5b). Fields 5 and 6 are omitted when `None`, so an absent run id hashes differently from any present one.
pub fn entry_hash(h: &EntryHeader<'_>) -> [u8; 32] {
    let mut row = CanonRow::new(ENTRY_DOMAIN);
    row.field(1, h.chain_id.as_bytes());
    row.field(2, &h.seq.to_be_bytes());
    row.field(3, &h.recorded_at_ms.to_be_bytes());
    row.field(4, h.event_type.as_bytes());
    if let Some(run) = h.run_id {
        row.field(5, run.as_uuid().as_bytes());
    }
    if let Some(actor) = h.actor_id {
        row.field(6, actor.as_uuid().as_bytes());
    }
    row.field(7, &h.payload_hash);
    row.field(8, &h.prev_hash);
    row.digest()
}

/// The largest `seq` a chain may hold (PostgreSQL `BIGINT`, spec 08 §3.1).
pub const MAX_SEQ: u64 = i64::MAX as u64;

/// Seals `ev` onto `head` (spec 08 §5.3). Pure: `seq = head.seq + 1`, `recorded_at_ms = max(now_ms,
/// head.recorded_at_ms)` (monotonic per chain, also when the clock goes backwards), `prev_hash = head.hash`, and
/// the payload as [`crate::AuditEvent::payload_json`] stores it, with its `payload_hash` and the `entry_hash`.
///
/// The size limit `audit.max_payload_size` depends on configuration, so the store checks it on the sealed payload
/// ([`payload::check_size`]). Fails with the payload's error, or `Storage` when the chain already holds
/// [`MAX_SEQ`] entries.
pub fn seal(head: &ChainHead, ev: &NewAuditEvent, now_ms: i64) -> Result<SealedEntry, AuditError> {
    let event_type = ev.event.event_type();
    let payload_version = ev.event.payload_version();
    let payload = ev.event.payload_json()?;
    let payload_hash = payload_hash(event_type, payload_version, &payload)?;
    let seq = head
        .seq
        .checked_add(1)
        .filter(|s| *s <= MAX_SEQ)
        .ok_or_else(|| AuditError::Storage("audit chain seq exhausted".into()))?;
    let recorded_at_ms = now_ms.max(head.recorded_at_ms);
    let entry_hash = entry_hash(&EntryHeader {
        chain_id: head.chain_id,
        seq,
        recorded_at_ms,
        event_type,
        run_id: ev.run_id,
        actor_id: ev.actor_id,
        payload_hash,
        prev_hash: head.hash,
    });
    Ok(SealedEntry {
        seq,
        recorded_at_ms,
        event_type,
        run_id: ev.run_id,
        actor_id: ev.actor_id,
        payload_version,
        payload,
        payload_hash,
        prev_hash: head.hash,
        entry_hash,
    })
}

/// The head after `e`, which [`seal`] sealed onto `head`.
pub fn advance(head: &ChainHead, e: &SealedEntry) -> ChainHead {
    ChainHead {
        chain_id: head.chain_id,
        workspace_id: head.workspace_id,
        seq: e.seq,
        hash: e.entry_hash,
        recorded_at_ms: e.recorded_at_ms,
    }
}

/// A canon encoding (spec 00 §10.1) of fixed-shape fields, built from canon's infallible pieces: the domain is a
/// valid constant, the tags increase, and every value is a fixed-size number, id or digest, or an event type. So
/// none of `canon::Encoder`'s error cases can occur and the hash functions above need no `Result`; tests check
/// the bytes against `canon::Encoder`.
struct CanonRow {
    buf: Vec<u8>,
}

impl CanonRow {
    fn new(domain: &'static str) -> CanonRow {
        let mut buf = Vec::with_capacity(160);
        buf.extend_from_slice(&canon::MAGIC);
        buf.push(canon::VERSION);
        let mut row = CanonRow { buf };
        row.field(0, domain.as_bytes());
        row
    }

    fn field(&mut self, tag: u8, value: &[u8]) {
        self.buf.push(tag);
        // An event type longer than 4 GiB cannot be stored; the saturation only avoids a panic path.
        let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
        self.buf.extend_from_slice(&len.to_be_bytes());
        self.buf.extend_from_slice(value);
    }

    fn digest(self) -> [u8; 32] {
        canon::sha256(&self.buf)
    }
}

#[cfg(test)]
mod tests;
