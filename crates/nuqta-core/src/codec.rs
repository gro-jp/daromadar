//! Binary codecs, version 1, little-endian (spec 02 §10.5). Used by the pg/redb rows and snapshots.
//!
//! ```text
//! vector   := dim × f32 LE                                   (length checked against the collection dimension)
//! payload  := u8 ver=1 | u16 n | n × (u16 klen | key | u8 tag | value)   keys strictly ascending by bytes
//!   tag 0 Null | 1 Bool: u8 0/1 | 2 Int: i64 | 3 Float: f64 | 4 Str: u32 len, bytes
//!       | 5 StrList: u32 n, n × (u32 len, bytes) | 6 IntList: u32 n, n × i64
//! spec     := u8 ver=1 | u16 nlen | name | u32 dimension | u8 metric(0 cos,1 dot,2 euclid)
//!             | u8 quant(0 f32,1 f16,2 int8) [int8: u8 rescore, f32 oversampling]
//!             | u8 index(0 exact,1 hnsw) [hnsw: u16 m, u16 ef_construction, u64 seed, u8 max_level]
//!             | u8 has_embedder [u16 len, bytes] | u16 nkeys, nkeys × (u16 len, key, u8 kind)
//! ```
//!
//! Decoding is strict: unknown version or tag, trailing bytes, unsorted or duplicate keys, invalid UTF-8, a bool
//! byte other than 0/1, or non-finite floats → [`NuqtaError::Corrupt`]. So `decode(b)` succeeds only for the
//! canonical encoding of its result. Encoders expect validated values (§4), whose counts and lengths fit the
//! field widths.

use crate::error::NuqtaError;
use crate::types::{
    CollectionName, CollectionSpec, HnswParams, IndexKind, KeyIndex, KeyIndexKind, Metric, Payload,
    PayloadValue, Quantization,
};

/// The codec version byte.
pub const VERSION: u8 = 1;

/// A little-endian byte writer.
#[derive(Debug, Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// An empty writer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// The bytes written.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
    /// Bytes written so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    /// Whether nothing was written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    /// Appends raw bytes.
    pub fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    /// Appends a `u8`.
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    /// Appends a `u16`.
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends a `u32`.
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends a `u64`.
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends an `i64`.
    pub fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends an `f32`.
    pub fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends an `f64`.
    pub fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends a length as `u16` (saturating; validated inputs fit).
    pub fn len16(&mut self, n: usize) {
        self.u16(u16::try_from(n).unwrap_or(u16::MAX));
    }
    /// Appends a length as `u32` (saturating; validated inputs fit).
    pub fn len32(&mut self, n: usize) {
        self.u32(u32::try_from(n).unwrap_or(u32::MAX));
    }
}

/// A strict little-endian byte reader; every failure is [`NuqtaError::Corrupt`].
#[derive(Debug)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// A reader at the start of `buf`.
    #[must_use]
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    /// Bytes not read yet.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }
    /// The next `n` bytes.
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")` when fewer remain.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], NuqtaError> {
        if self.remaining() < n {
            return Err(NuqtaError::Corrupt("truncated"));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], NuqtaError> {
        let mut a = [0u8; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    /// Reads a `u8`.
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")`.
    pub fn u8(&mut self) -> Result<u8, NuqtaError> {
        Ok(self.arr::<1>()?[0])
    }
    /// Reads a `u16`.
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")`.
    pub fn u16(&mut self) -> Result<u16, NuqtaError> {
        Ok(u16::from_le_bytes(self.arr()?))
    }
    /// Reads a `u32`.
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")`.
    pub fn u32(&mut self) -> Result<u32, NuqtaError> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    /// Reads a `u64`.
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")`.
    pub fn u64(&mut self) -> Result<u64, NuqtaError> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    /// Reads an `i64`.
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")`.
    pub fn i64(&mut self) -> Result<i64, NuqtaError> {
        Ok(i64::from_le_bytes(self.arr()?))
    }
    /// Reads an `f32` (any bit pattern).
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")`.
    pub fn f32(&mut self) -> Result<f32, NuqtaError> {
        Ok(f32::from_le_bytes(self.arr()?))
    }
    /// Reads an `f64` (any bit pattern).
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")`.
    pub fn f64(&mut self) -> Result<f64, NuqtaError> {
        Ok(f64::from_le_bytes(self.arr()?))
    }
    /// Reads a 0/1 byte.
    ///
    /// # Errors
    ///
    /// `Corrupt("bool")` for any other value.
    pub fn bool(&mut self) -> Result<bool, NuqtaError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(NuqtaError::Corrupt("bool")),
        }
    }
    /// Reads `len` bytes of UTF-8.
    ///
    /// # Errors
    ///
    /// `Corrupt("truncated")` or `Corrupt("utf8")`.
    pub fn str(&mut self, len: usize) -> Result<&'a str, NuqtaError> {
        std::str::from_utf8(self.take(len)?).map_err(|_| NuqtaError::Corrupt("utf8"))
    }
    /// Fails unless every byte was read.
    ///
    /// # Errors
    ///
    /// `Corrupt("trailing bytes")`.
    pub fn finish(&self) -> Result<(), NuqtaError> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(NuqtaError::Corrupt("trailing bytes"))
        }
    }
}

fn usize_of(v: u32) -> usize {
    usize::try_from(v).unwrap_or(usize::MAX)
}

/// `dim × f32 LE`.
#[must_use]
pub fn encode_vector(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

/// Decodes a vector of exactly `dim` finite components.
///
/// # Errors
///
/// `Corrupt("vector length")` or `Corrupt("float")`.
pub fn decode_vector(b: &[u8], dim: u32) -> Result<Vec<f32>, NuqtaError> {
    if b.len() != usize_of(dim).saturating_mul(4) {
        return Err(NuqtaError::Corrupt("vector length"));
    }
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let v = f32::from_le_bytes(*c);
            if v.is_finite() {
                Ok(v)
            } else {
                Err(NuqtaError::Corrupt("float"))
            }
        })
        .collect()
}

/// Writes the payload codec into `w`.
pub fn write_payload(w: &mut Writer, p: &Payload) {
    w.u8(VERSION);
    w.len16(p.len());
    for (k, v) in p {
        w.len16(k.len());
        w.bytes(k.as_bytes());
        match v {
            PayloadValue::Null => w.u8(0),
            PayloadValue::Bool(b) => {
                w.u8(1);
                w.u8(u8::from(*b));
            }
            PayloadValue::Int(n) => {
                w.u8(2);
                w.i64(*n);
            }
            PayloadValue::Float(x) => {
                w.u8(3);
                w.f64(*x);
            }
            PayloadValue::Str(s) => {
                w.u8(4);
                w.len32(s.len());
                w.bytes(s.as_bytes());
            }
            PayloadValue::StrList(l) => {
                w.u8(5);
                w.len32(l.len());
                for s in l {
                    w.len32(s.len());
                    w.bytes(s.as_bytes());
                }
            }
            PayloadValue::IntList(l) => {
                w.u8(6);
                w.len32(l.len());
                for n in l {
                    w.i64(*n);
                }
            }
        }
    }
}

/// The payload codec.
#[must_use]
pub fn encode_payload(p: &Payload) -> Vec<u8> {
    let mut w = Writer::new();
    write_payload(&mut w, p);
    w.into_bytes()
}

/// Reads one payload from `r` (strict).
///
/// # Errors
///
/// `Corrupt` with the failing rule.
pub fn read_payload(r: &mut Reader<'_>) -> Result<Payload, NuqtaError> {
    if r.u8()? != VERSION {
        return Err(NuqtaError::Corrupt("payload version"));
    }
    let n = r.u16()?;
    let mut out = Payload::new();
    let mut prev: Option<&str> = None;
    for _ in 0..n {
        let klen = usize::from(r.u16()?);
        let key = r.str(klen)?;
        if prev.is_some_and(|p| p.as_bytes() >= key.as_bytes()) {
            return Err(NuqtaError::Corrupt("key order"));
        }
        prev = Some(key);
        let v = match r.u8()? {
            0 => PayloadValue::Null,
            1 => PayloadValue::Bool(r.bool()?),
            2 => PayloadValue::Int(r.i64()?),
            3 => {
                let x = r.f64()?;
                if !x.is_finite() {
                    return Err(NuqtaError::Corrupt("float"));
                }
                PayloadValue::Float(x)
            }
            4 => {
                let len = usize_of(r.u32()?);
                PayloadValue::Str(r.str(len)?.to_owned())
            }
            5 => {
                let n = usize_of(r.u32()?);
                let mut l = Vec::with_capacity(n.min(r.remaining() / 4));
                for _ in 0..n {
                    let len = usize_of(r.u32()?);
                    l.push(r.str(len)?.to_owned());
                }
                PayloadValue::StrList(l)
            }
            6 => {
                let n = usize_of(r.u32()?);
                let mut l = Vec::with_capacity(n.min(r.remaining() / 8));
                for _ in 0..n {
                    l.push(r.i64()?);
                }
                PayloadValue::IntList(l)
            }
            _ => return Err(NuqtaError::Corrupt("payload tag")),
        };
        out.insert(key.to_owned(), v);
    }
    Ok(out)
}

/// Decodes a payload; the whole input must be consumed.
///
/// # Errors
///
/// `Corrupt` with the failing rule.
pub fn decode_payload(b: &[u8]) -> Result<Payload, NuqtaError> {
    let mut r = Reader::new(b);
    let p = read_payload(&mut r)?;
    r.finish()?;
    Ok(p)
}

/// Writes the spec codec into `w`.
pub fn write_spec(w: &mut Writer, s: &CollectionSpec) {
    w.u8(VERSION);
    w.len16(s.name.as_str().len());
    w.bytes(s.name.as_str().as_bytes());
    w.u32(s.dimension);
    w.u8(match s.metric {
        Metric::Cosine => 0,
        Metric::Dot => 1,
        Metric::Euclidean => 2,
    });
    match s.quantization {
        Quantization::F32 => w.u8(0),
        Quantization::F16 => w.u8(1),
        Quantization::Int8 {
            rescore,
            oversampling,
        } => {
            w.u8(2);
            w.u8(u8::from(rescore));
            w.f32(oversampling);
        }
    }
    match s.index {
        IndexKind::Exact => w.u8(0),
        IndexKind::Hnsw(p) => {
            w.u8(1);
            w.u16(p.m);
            w.u16(p.ef_construction);
            w.u64(p.seed);
            w.u8(p.max_level);
        }
    }
    match &s.embedder {
        None => w.u8(0),
        Some(e) => {
            w.u8(1);
            w.len16(e.len());
            w.bytes(e.as_bytes());
        }
    }
    w.len16(s.indexed_keys.len());
    for k in &s.indexed_keys {
        w.len16(k.key.len());
        w.bytes(k.key.as_bytes());
        w.u8(match k.kind {
            KeyIndexKind::Keyword => 0,
            KeyIndexKind::Integer => 1,
        });
    }
}

/// The spec codec.
#[must_use]
pub fn encode_spec(s: &CollectionSpec) -> Vec<u8> {
    let mut w = Writer::new();
    write_spec(&mut w, s);
    w.into_bytes()
}

/// Reads one spec from `r` (strict).
///
/// # Errors
///
/// `Corrupt` with the failing rule.
pub fn read_spec(r: &mut Reader<'_>) -> Result<CollectionSpec, NuqtaError> {
    if r.u8()? != VERSION {
        return Err(NuqtaError::Corrupt("spec version"));
    }
    let nlen = usize::from(r.u16()?);
    let name = CollectionName::parse(r.str(nlen)?).map_err(|_| NuqtaError::Corrupt("name"))?;
    let dimension = r.u32()?;
    let metric = match r.u8()? {
        0 => Metric::Cosine,
        1 => Metric::Dot,
        2 => Metric::Euclidean,
        _ => return Err(NuqtaError::Corrupt("metric")),
    };
    let quantization = match r.u8()? {
        0 => Quantization::F32,
        1 => Quantization::F16,
        2 => {
            let rescore = r.bool()?;
            let oversampling = r.f32()?;
            if !oversampling.is_finite() {
                return Err(NuqtaError::Corrupt("float"));
            }
            Quantization::Int8 {
                rescore,
                oversampling,
            }
        }
        _ => return Err(NuqtaError::Corrupt("quantization")),
    };
    let index = match r.u8()? {
        0 => IndexKind::Exact,
        1 => IndexKind::Hnsw(HnswParams {
            m: r.u16()?,
            ef_construction: r.u16()?,
            seed: r.u64()?,
            max_level: r.u8()?,
        }),
        _ => return Err(NuqtaError::Corrupt("index")),
    };
    let embedder = if r.bool()? {
        let len = usize::from(r.u16()?);
        Some(r.str(len)?.to_owned())
    } else {
        None
    };
    let nkeys = r.u16()?;
    let mut indexed_keys: Vec<KeyIndex> = Vec::with_capacity(usize::from(nkeys).min(r.remaining()));
    for _ in 0..nkeys {
        let len = usize::from(r.u16()?);
        let key = r.str(len)?.to_owned();
        if indexed_keys
            .last()
            .is_some_and(|p| p.key.as_bytes() >= key.as_bytes())
        {
            return Err(NuqtaError::Corrupt("key order"));
        }
        let kind = match r.u8()? {
            0 => KeyIndexKind::Keyword,
            1 => KeyIndexKind::Integer,
            _ => return Err(NuqtaError::Corrupt("key kind")),
        };
        indexed_keys.push(KeyIndex { key, kind });
    }
    Ok(CollectionSpec {
        name,
        dimension,
        metric,
        quantization,
        index,
        embedder,
        indexed_keys,
    })
}

/// Decodes a spec; the whole input must be consumed.
///
/// # Errors
///
/// `Corrupt` with the failing rule.
pub fn decode_spec(b: &[u8]) -> Result<CollectionSpec, NuqtaError> {
    let mut r = Reader::new(b);
    let s = read_spec(&mut r)?;
    r.finish()?;
    Ok(s)
}

#[cfg(test)]
mod tests;
