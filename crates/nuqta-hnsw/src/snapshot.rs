//! Snapshot format, version 1 (spec 02 §15): a self-contained image of one `CollectionIndex` at `applied_lsn`,
//! including tombstoned slots (their vectors are needed for navigation). All integers little-endian.
//!
//! ```text
//! magic        8 bytes  "NUQTASN\x01"
//! format       u16      = 1
//! header_len   u32
//! header       spec codec (§10.5) | u64 snapshot_lsn | u32 slot_count | u64 live_count
//!              | u32 entry_slot (u32::MAX = none) | u8 top_level | u8 kernel_flags (bit0 simd-wide; informational)
//! slots        slot_count × (16-byte id | u64 lsn | u8 level | u8 flags bit0=tombstone)
//! vectors      per representation present, in this order: f32 (slot_count×d×4) | f16 (slot_count×d×2)
//!              | i8 (slot_count×d) | scale (slot_count×4) | norm_sq (slot_count×4)
//! graph        (absent for Exact) layer0: slot_count × (u16 len | len × u32) ; upper: u32 count, count × (u32 slot,
//!              u8 levels, levels × (u16 len | len × u32))
//! payloads     live_count × (u32 slot | u32 len | payload codec)
//! trailer      32 bytes SHA-256 of all preceding bytes
//! ```
//!
//! Loading verifies, in order: length ≥ minimum, magic, format = 1, trailer digest, spec equals the collection's
//! spec, `snapshot_lsn ≤ head`, every count and length consistent, neighbour slots < slot_count. A failure rejects
//! the snapshot with a static reason.

use std::collections::BTreeMap;

use half::f16;
use nuqta_core::codec::{Reader, Writer, decode_payload, read_spec, write_payload, write_spec};
use nuqta_core::filter::KeyIndexes;
use nuqta_core::{CollectionSpec, IndexKind, Lsn, PointId};
use roaring::RoaringBitmap;
use sha2::{Digest, Sha256};

use crate::arena::layout;
use crate::graph::Graph;
use crate::index::{CollectionIndex, SlotMeta};

/// The 8 magic bytes.
pub const MAGIC: &[u8; 8] = b"NUQTASN\x01";
/// The format version written and accepted.
pub const FORMAT: u16 = 1;
const MIN_LEN: usize = 8 + 2 + 4 + 32;

fn len16(w: &mut Writer, n: usize) {
    w.len16(n);
}

/// Serialises an index (call under its read lock).
pub(crate) fn encode(ix: &CollectionIndex) -> Vec<u8> {
    let mut header = Writer::new();
    write_spec(&mut header, &ix.spec);
    header.u64(ix.applied_lsn.0);
    header.u32(ix.n_slots());
    header.u64(ix.live_count());
    let (entry, top) = ix.graph.as_ref().map_or((u32::MAX, 0), |g| {
        (g.entry.unwrap_or(u32::MAX), g.top_level)
    });
    header.u32(entry);
    header.u8(top);
    header.u8(u8::from(nuqta_core::kernels::SIMD_WIDE)); // kernel_flags bit 0, informational (§15)
    let header = header.into_bytes();

    let mut w = Writer::new();
    w.bytes(MAGIC);
    w.u16(FORMAT);
    w.len32(header.len());
    w.bytes(&header);
    for (i, m) in ix.slots.iter().enumerate() {
        w.bytes(m.id.as_bytes());
        w.u64(m.lsn.0);
        w.u8(m.level);
        let slot = u32::try_from(i).unwrap_or(u32::MAX);
        w.u8(u8::from(!ix.live.contains(slot)));
    }
    let v = &ix.vectors;
    if let Some(a) = &v.f32 {
        a.iter().for_each(|x| w.f32(*x));
    }
    if let Some(a) = &v.f16 {
        a.iter().for_each(|x| w.u16(x.to_bits()));
    }
    if let Some(a) = &v.i8 {
        a.iter().for_each(|x| w.bytes(&x.to_le_bytes()));
    }
    if let Some(a) = &v.scale {
        a.iter().for_each(|x| w.f32(*x));
    }
    if let Some(a) = &v.norm_sq {
        a.iter().for_each(|x| w.f32(*x));
    }
    if let Some(g) = &ix.graph {
        for s in 0..ix.n_slots() {
            let n = g.neighbours(s, 0);
            len16(&mut w, n.len());
            n.iter().for_each(|x| w.u32(*x));
        }
        w.len32(g.upper.len());
        for (slot, levels) in &g.upper {
            w.u32(*slot);
            w.u8(u8::try_from(levels.len()).unwrap_or(u8::MAX));
            for l in levels {
                len16(&mut w, l.len());
                l.iter().for_each(|x| w.u32(*x));
            }
        }
    }
    for s in &ix.live {
        if let Some(p) = &ix.slots[usize::try_from(s).unwrap_or(usize::MAX)].payload {
            let mut pw = Writer::new();
            write_payload(&mut pw, p);
            let pb = pw.into_bytes();
            w.u32(s);
            w.len32(pb.len());
            w.bytes(&pb);
        }
    }
    let mut out = w.into_bytes();
    let digest: [u8; 32] = Sha256::digest(&out).into();
    out.extend_from_slice(&digest);
    out
}

fn n_of(v: u32) -> usize {
    usize::try_from(v).unwrap_or(usize::MAX)
}

/// Reads `count` values of `size` bytes each with `f`, checking the length first.
fn read_vec<T>(
    r: &mut Reader<'_>,
    count: usize,
    size: usize,
    f: impl Fn(&[u8]) -> T,
) -> Result<Vec<T>, &'static str> {
    let bytes = count.checked_mul(size).ok_or("counts")?;
    let b = r.take(bytes).map_err(|_| "counts")?;
    Ok(b.chunks(size.max(1)).map(f).collect())
}

/// Decodes and verifies a snapshot of the collection with `spec` (at most `head`), for `incarnation`.
pub(crate) fn decode(
    blob: &[u8],
    spec: &CollectionSpec,
    head: Lsn,
    incarnation: u64,
) -> Result<CollectionIndex, &'static str> {
    if blob.len() < MIN_LEN {
        return Err("too short");
    }
    if &blob[..8] != MAGIC {
        return Err("magic");
    }
    if u16::from_le_bytes([blob[8], blob[9]]) != FORMAT {
        return Err("format");
    }
    let (body, trailer) = blob.split_at(blob.len() - 32);
    let digest: [u8; 32] = Sha256::digest(body).into();
    if digest.as_slice() != trailer {
        return Err("digest");
    }
    let mut r = Reader::new(&body[10..]);
    let header_len = n_of(r.u32().map_err(|_| "counts")?);
    let header = r.take(header_len).map_err(|_| "counts")?;
    let mut h = Reader::new(header);
    let snap_spec = read_spec(&mut h).map_err(|_| "header")?;
    if &snap_spec != spec {
        return Err("spec");
    }
    let lsn = Lsn(h.u64().map_err(|_| "header")?);
    if lsn > head {
        return Err("lsn above head");
    }
    let slot_count = h.u32().map_err(|_| "header")?;
    let live_count = h.u64().map_err(|_| "header")?;
    let entry = h.u32().map_err(|_| "header")?;
    let top_level = h.u8().map_err(|_| "header")?;
    let _kernel_flags = h.u8().map_err(|_| "header")?;
    h.finish().map_err(|_| "header")?;

    let mut ix = CollectionIndex::new(spec.clone(), incarnation);
    let n = n_of(slot_count);
    let max_level = match spec.index {
        IndexKind::Hnsw(p) => p.max_level,
        IndexKind::Exact => 0,
    };
    let mut flags = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        let id_bytes: [u8; 16] = r
            .take(16)
            .map_err(|_| "counts")?
            .try_into()
            .map_err(|_| "counts")?;
        let slot_lsn = Lsn(r.u64().map_err(|_| "counts")?);
        let level = r.u8().map_err(|_| "counts")?;
        let flag = r.u8().map_err(|_| "counts")?;
        if flag > 1 || level > max_level || slot_lsn > lsn {
            return Err("counts");
        }
        ix.slots.push(SlotMeta {
            id: PointId::from_u128(u128::from_be_bytes(id_bytes)),
            lsn: slot_lsn,
            level,
            payload: None,
        });
        flags.push(flag == 1);
    }
    let dim = ix.vectors.dim;
    let rows = n.checked_mul(dim).ok_or("counts")?;
    let (f, hf, q) = layout(spec.quantization);
    if f {
        ix.vectors.f32 = Some(read_vec(&mut r, rows, 4, |c| {
            f32::from_le_bytes([c[0], c[1], c[2], c[3]])
        })?);
    }
    if hf {
        ix.vectors.f16 = Some(read_vec(&mut r, rows, 2, |c| {
            f16::from_bits(u16::from_le_bytes([c[0], c[1]]))
        })?);
    }
    if q {
        ix.vectors.i8 = Some(read_vec(&mut r, rows, 1, |c| i8::from_le_bytes([c[0]]))?);
        ix.vectors.scale = Some(read_vec(&mut r, n, 4, |c| {
            f32::from_le_bytes([c[0], c[1], c[2], c[3]])
        })?);
        ix.vectors.norm_sq = Some(read_vec(&mut r, n, 4, |c| {
            f32::from_le_bytes([c[0], c[1], c[2], c[3]])
        })?);
    }
    let floats_ok = [&ix.vectors.f32, &ix.vectors.scale, &ix.vectors.norm_sq]
        .iter()
        .all(|a| a.as_ref().is_none_or(|v| v.iter().all(|x| x.is_finite())))
        && ix
            .vectors
            .f16
            .as_ref()
            .is_none_or(|v| v.iter().all(|x| x.is_finite()));
    if !floats_ok {
        return Err("counts");
    }
    if let Some(g) = &mut ix.graph {
        read_graph(&mut r, g, &ix.slots, entry, top_level)?;
    } else if entry != u32::MAX || top_level != 0 {
        return Err("counts");
    }
    // Live slots and payloads.
    let mut live = RoaringBitmap::new();
    for (i, t) in flags.iter().enumerate() {
        if !t {
            live.insert(u32::try_from(i).map_err(|_| "counts")?);
        }
    }
    if live.len() != live_count {
        return Err("counts");
    }
    let mut key_indexes = KeyIndexes::new(&spec.indexed_keys);
    let mut by_id = BTreeMap::new();
    let mut prev: Option<u32> = None;
    for _ in 0..live_count {
        let slot = r.u32().map_err(|_| "counts")?;
        if !live.contains(slot) || prev.is_some_and(|p| p >= slot) {
            return Err("counts");
        }
        prev = Some(slot);
        let len = n_of(r.u32().map_err(|_| "counts")?);
        let p = decode_payload(r.take(len).map_err(|_| "counts")?).map_err(|_| "payload")?;
        key_indexes.insert(slot, &p);
        let m = &mut ix.slots[n_of(slot)];
        if by_id.insert(m.id, slot).is_some() {
            return Err("counts");
        }
        m.payload = Some(p);
    }
    if r.remaining() != 0 {
        return Err("counts");
    }
    ix.tombstones = u64::try_from(n).unwrap_or(u64::MAX) - live_count;
    ix.live = live;
    ix.by_id = by_id;
    ix.key_indexes = key_indexes;
    ix.applied_lsn = lsn;
    Ok(ix)
}

fn read_list(r: &mut Reader<'_>, cap: usize, slot_count: u32) -> Result<Vec<u32>, &'static str> {
    let len = usize::from(r.u16().map_err(|_| "counts")?);
    if len > cap {
        return Err("counts");
    }
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        let s = r.u32().map_err(|_| "counts")?;
        if s >= slot_count {
            return Err("neighbour");
        }
        out.push(s);
    }
    Ok(out)
}

fn read_graph(
    r: &mut Reader<'_>,
    g: &mut Graph,
    slots: &[SlotMeta],
    entry: u32,
    top_level: u8,
) -> Result<(), &'static str> {
    let slot_count = u32::try_from(slots.len()).map_err(|_| "counts")?;
    for s in 0..slot_count {
        g.add_slot(s, 0);
        let list = read_list(r, g.m0, slot_count)?;
        g.set_neighbours(s, 0, &list);
    }
    let count = r.u32().map_err(|_| "counts")?;
    let expected = slots.iter().filter(|m| m.level > 0).count();
    if n_of(count) != expected {
        return Err("counts");
    }
    let mut prev: Option<u32> = None;
    for _ in 0..count {
        let slot = r.u32().map_err(|_| "counts")?;
        let levels = r.u8().map_err(|_| "counts")?;
        let m = slots.get(n_of(slot)).ok_or("counts")?;
        if m.level != levels || levels == 0 || prev.is_some_and(|p| p >= slot) {
            return Err("counts");
        }
        prev = Some(slot);
        let mut ls = Vec::with_capacity(usize::from(levels));
        for _ in 0..levels {
            ls.push(read_list(r, g.m, slot_count)?);
        }
        g.upper.insert(slot, ls);
    }
    if entry == u32::MAX {
        if slot_count != 0 || top_level != 0 {
            return Err("counts");
        }
        g.entry = None;
    } else {
        let m = slots.get(n_of(entry)).ok_or("counts")?;
        if m.level != top_level {
            return Err("counts");
        }
        g.entry = Some(entry);
    }
    g.top_level = top_level;
    Ok(())
}
