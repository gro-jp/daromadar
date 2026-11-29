//! Canonical binary encoding (`DRCN` v1) used for every hash, signature and MAC (spec 00 §10).
//!
//! `canon` is the only encoding daromadar hashes, signs or MACs (audit entries, checkpoints, call
//! digests, grant digests, control-row MACs). `serde_json` output is never hashed directly.
//!
//! # Layout (normative, spec 00 §10.1)
//!
//! ```text
//! encoding      = magic version domain-field *field
//! magic         = "DRCN"
//! version       = 0x01
//! domain-field  = 0x00 len:u32be domain          ; tag 0 is reserved for the domain label
//! field         = tag:u8 len:u32be value         ; tag 1..=255, strictly increasing
//! domain        = 1*64( a-z / 0-9 / "." / "_" / "-" )
//! ```
//!
//! A field whose `Option` is `None` is omitted; `Some(empty)` is present with `len = 0`, so the two
//! never collide. The value encodings of each [`Value`] variant are listed on the variant.
//!
//! # Example
//!
//! ```
//! use daromadar_types::canon::{self, Encoder, Value};
//!
//! let mut e = Encoder::new("test.fields")?;
//! e.field(1, Value::U64(1))?
//!     .field(2, Value::Str("a"))?
//!     .field(3, Value::Bool(true))?
//!     .opt_field(4, None)?;
//! let bytes = e.finish();
//! assert_eq!(&bytes[..4], b"DRCN");
//!
//! let decoded = canon::decode(&bytes)?;
//! assert_eq!(decoded.domain, "test.fields");
//! assert_eq!(decoded.field(2), Some(&b"a"[..]));
//! assert_eq!(decoded.field(4), None);
//! # Ok::<(), daromadar_types::canon::CanonError>(())
//! ```

use sha2::Digest as _;

/// The four magic bytes every top-level encoding starts with.
pub const MAGIC: [u8; 4] = *b"DRCN";
/// The encoding version this crate writes and reads.
pub const VERSION: u8 = 1;
/// Maximum total size of one encoding (16 MiB).
pub const MAX_LEN: usize = 16 * 1024 * 1024;
/// Maximum length of a domain label in bytes.
pub const MAX_DOMAIN_LEN: usize = 64;

/// Bytes before the domain field: magic and version.
const HEADER_LEN: usize = MAGIC.len() + 1;
/// Bytes of a field header: tag and length.
const FIELD_HEADER_LEN: usize = 1 + 4;

/// Why an encoding could not be built or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CanonError {
    /// Field tags must be strictly increasing.
    #[error("tag order: {next} after {prev}")]
    TagOrder {
        /// The tag written before.
        prev: u8,
        /// The tag that came next.
        next: u8,
    },
    /// Tag 0 is the domain label and cannot be used for a field.
    #[error("tag 0 is reserved")]
    ReservedTag,
    /// The domain label is empty, longer than 64 bytes or has a character outside `a-z 0-9 . _ -`.
    #[error("invalid domain label")]
    BadDomain,
    /// The encoding would exceed [`MAX_LEN`].
    #[error("encoding exceeds MAX_LEN")]
    TooLarge,
    /// A `Set` holds two elements with the same encoding.
    #[error("duplicate set element")]
    DuplicateElement,
    /// A `Map` holds two keys with the same encoding.
    #[error("duplicate map key")]
    DuplicateKey,
    /// The input ends inside a field.
    #[error("truncated input")]
    Truncated,
    /// The input does not start with [`MAGIC`].
    #[error("bad magic")]
    BadMagic,
    /// The input has a version other than [`VERSION`].
    #[error("unsupported version {0}")]
    UnsupportedVersion(u8),
    /// A JSON number has no `i64`, `u64` or `f64` form (only possible with serde_json's
    /// `arbitrary_precision`, which rule R9 keeps out of the build).
    #[error("JSON number has no i64, u64 or f64 form")]
    BadNumber,
}

/// One field value. Each variant documents its value bytes (spec 00 §10.2).
#[derive(Debug, Clone, PartialEq)]
pub enum Value<'a> {
    /// `0x00` or `0x01`.
    Bool(bool),
    /// 4 bytes big-endian. Also used for `u16` values such as `TaintSet` bits.
    U32(u32),
    /// 8 bytes big-endian.
    U64(u64),
    /// 8 bytes big-endian two's complement (timestamps `EpochMs`).
    I64(i64),
    /// The raw bytes.
    Bytes(&'a [u8]),
    /// UTF-8 bytes, no normalisation.
    Str(&'a str),
    /// 16 bytes in RFC 9562 byte order.
    Uuid(uuid::Uuid),
    /// 32 bytes (a SHA-256 digest).
    Digest(&'a [u8; 32]),
    /// A nested `domain-field *field` without magic and version (from [`Encoder::finish_record`]).
    Record(Record),
    /// `count:u32be`, then per element `len:u32be bytes`, in the given order.
    List(Vec<Value<'a>>),
    /// Like `List`, elements sorted by encoded bytes; a duplicate is [`CanonError::DuplicateElement`].
    ///
    /// The size budget is checked while the elements are encoded, before they are sorted, so a set
    /// that is both too large and has a duplicate is [`CanonError::TooLarge`].
    Set(Vec<Value<'a>>),
    /// `count:u32be`, then per entry `klen k vlen v`, sorted by key bytes; a duplicate key is
    /// [`CanonError::DuplicateKey`].
    ///
    /// As with `Set`, a map that is both too large and has a duplicate key is
    /// [`CanonError::TooLarge`].
    Map(Vec<(Value<'a>, Value<'a>)>),
    /// The `jv` JSON encoding: tagged null/bool/number/string/array/object, object keys sorted.
    Json(&'a serde_json::Value),
}

/// An encoded nested record (`domain-field *field`, no magic or version).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Record {
    bytes: Vec<u8>,
}

impl Record {
    /// The encoded bytes of the record.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The encoded bytes of the record, owned.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Decodes the record into its domain and fields.
    pub fn decode(&self) -> Result<Decoded, CanonError> {
        decode_record(&self.bytes)
    }
}

/// Builds one encoding: the domain label first, then fields with strictly increasing tags.
#[derive(Debug, Clone)]
pub struct Encoder {
    /// `domain-field *field` (magic and version are added by [`Encoder::finish`]).
    buf: Vec<u8>,
    last_tag: u8,
}

impl Encoder {
    /// Starts an encoding with the given domain label (tag 0).
    pub fn new(domain: &str) -> Result<Self, CanonError> {
        check_domain(domain)?;
        Ok(Self {
            buf: record_start(domain),
            last_tag: 0,
        })
    }

    /// Writes field `tag` (1..=255, greater than every tag written before).
    pub fn field(&mut self, tag: u8, v: Value<'_>) -> Result<&mut Self, CanonError> {
        self.check_tag(tag)?;
        // The value may use what is left of MAX_LEN after everything already written and this
        // field's header; the budget is passed down so no nested part copies past it.
        let budget = MAX_LEN
            .saturating_sub(HEADER_LEN)
            .saturating_sub(self.buf.len())
            .saturating_sub(FIELD_HEADER_LEN);
        let mut value = Vec::new();
        encode_value(&v, &mut value, budget)?;
        if HEADER_LEN + self.buf.len() + FIELD_HEADER_LEN + value.len() > MAX_LEN {
            return Err(CanonError::TooLarge);
        }
        push_field(&mut self.buf, tag, &value);
        self.last_tag = tag;
        Ok(self)
    }

    /// Writes field `tag` if `v` is `Some`; omits it if `None`. The tag is checked and consumed
    /// either way, so a later field must still use a higher tag.
    pub fn opt_field(&mut self, tag: u8, v: Option<Value<'_>>) -> Result<&mut Self, CanonError> {
        match v {
            Some(v) => self.field(tag, v),
            None => {
                self.check_tag(tag)?;
                self.last_tag = tag;
                Ok(self)
            }
        }
    }

    /// The complete encoding: magic, version, domain field and fields.
    pub fn finish(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.buf.len());
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&self.buf);
        out
    }

    /// The encoding as a nested [`Record`] (no magic, no version), for `Value::Record`.
    pub fn finish_record(self) -> Record {
        Record { bytes: self.buf }
    }

    fn check_tag(&self, tag: u8) -> Result<(), CanonError> {
        if tag == 0 {
            Err(CanonError::ReservedTag)
        } else if tag <= self.last_tag {
            Err(CanonError::TagOrder {
                prev: self.last_tag,
                next: tag,
            })
        } else {
            Ok(())
        }
    }
}

/// A type with one canonical encoding under one domain.
pub trait Canonical {
    /// The domain label, e.g. `"daromadar.audit.entry.v1"`.
    const DOMAIN: &'static str;
    /// Writes the fields (tags from 1, increasing) into an encoder started with [`Self::DOMAIN`].
    fn encode(&self, e: &mut Encoder) -> Result<(), CanonError>;
}

/// The complete encoding of `v`.
pub fn to_bytes<T: Canonical>(v: &T) -> Result<Vec<u8>, CanonError> {
    let mut e = Encoder::new(T::DOMAIN)?;
    v.encode(&mut e)?;
    Ok(e.finish())
}

/// SHA-256 of [`to_bytes`].
pub fn digest<T: Canonical>(v: &T) -> Result<[u8; 32], CanonError> {
    to_bytes(v).map(|bytes| sha256(&bytes))
}

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    sha2::Sha256::digest(bytes).into()
}

/// `true` if `domain` is a valid domain label (1 to 64 bytes of `a-z 0-9 . _ -`).
pub fn is_valid_domain(domain: &str) -> bool {
    check_domain(domain).is_ok()
}

/// Generic view of an encoding, for tests, fuzzing and the audit verifier's diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    /// The domain label (tag 0).
    pub domain: String,
    /// `(tag, value bytes)` in tag order.
    pub fields: Vec<(u8, Vec<u8>)>,
}

impl Decoded {
    /// The value bytes of field `tag`, if present.
    pub fn field(&self, tag: u8) -> Option<&[u8]> {
        self.fields
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, v)| v.as_slice())
    }
}

/// Decodes a complete encoding (magic, version, domain field, fields). It checks the framing,
/// the domain label and the tag order; it does not interpret field values.
pub fn decode(bytes: &[u8]) -> Result<Decoded, CanonError> {
    if bytes.len() > MAX_LEN {
        return Err(CanonError::TooLarge);
    }
    let magic_len = bytes.len().min(MAGIC.len());
    if bytes.get(..magic_len) != MAGIC.get(..magic_len) {
        return Err(CanonError::BadMagic);
    }
    let (Some(&version), Some(body)) = (bytes.get(MAGIC.len()), bytes.get(HEADER_LEN..)) else {
        return Err(CanonError::Truncated);
    };
    if version != VERSION {
        return Err(CanonError::UnsupportedVersion(version));
    }
    decode_record(body)
}

/// Decodes a nested [`Record`]'s bytes (`domain-field *field`, no magic or version).
pub fn decode_record(bytes: &[u8]) -> Result<Decoded, CanonError> {
    if bytes.len() > MAX_LEN {
        return Err(CanonError::TooLarge);
    }
    let mut reader = Reader { rest: bytes };
    let (tag, domain) = reader.field()?;
    if tag != 0 {
        return Err(CanonError::BadDomain);
    }
    let domain = std::str::from_utf8(domain).map_err(|_| CanonError::BadDomain)?;
    check_domain(domain)?;
    let mut fields = Vec::new();
    let mut prev = 0u8;
    while !reader.rest.is_empty() {
        let (tag, value) = reader.field()?;
        if tag == 0 {
            return Err(CanonError::ReservedTag);
        }
        if tag <= prev {
            return Err(CanonError::TagOrder { prev, next: tag });
        }
        prev = tag;
        fields.push((tag, value.to_vec()));
    }
    Ok(Decoded {
        domain: domain.to_owned(),
        fields,
    })
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CanonError> {
        if self.rest.len() < n {
            return Err(CanonError::Truncated);
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn field(&mut self) -> Result<(u8, &'a [u8]), CanonError> {
        let header = self.take(FIELD_HEADER_LEN)?;
        let tag = header[0];
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        let len = usize::try_from(len).map_err(|_| CanonError::Truncated)?;
        Ok((tag, self.take(len)?))
    }
}

fn check_domain(domain: &str) -> Result<(), CanonError> {
    let ok = !domain.is_empty()
        && domain.len() <= MAX_DOMAIN_LEN
        && domain
            .bytes()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(CanonError::BadDomain)
    }
}

/// `domain-field` of an already validated domain (at most 64 bytes, so the length always fits).
pub(crate) fn record_start(domain: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(FIELD_HEADER_LEN + domain.len() + 64);
    push_field(&mut buf, 0, domain.as_bytes());
    buf
}

/// Appends `tag len value` to `buf`. Callers keep `value` below [`MAX_LEN`], so the length fits
/// in a `u32`.
pub(crate) fn push_field(buf: &mut Vec<u8>, tag: u8, value: &[u8]) {
    buf.push(tag);
    put_len(buf, value.len());
    buf.extend_from_slice(value);
}

/// Appends a `u32be` length. Every caller has checked `n <= MAX_LEN` (16 MiB < `u32::MAX`), so
/// the saturation below never takes effect; it only avoids a panic path.
fn put_len(buf: &mut Vec<u8>, n: usize) {
    let n = u32::try_from(n).unwrap_or(u32::MAX);
    buf.extend_from_slice(&n.to_be_bytes());
}

/// `TooLarge` if `out` has grown past `limit`.
fn check_len(out: &[u8], limit: usize) -> Result<(), CanonError> {
    if out.len() > limit {
        Err(CanonError::TooLarge)
    } else {
        Ok(())
    }
}

/// Appends a `count:u32be`, refusing a count above [`MAX_LEN`] or no room left under `limit`.
fn put_count(out: &mut Vec<u8>, n: usize, limit: usize) -> Result<(), CanonError> {
    if n > MAX_LEN || out.len().saturating_add(4) > limit {
        return Err(CanonError::TooLarge);
    }
    put_len(out, n);
    Ok(())
}

/// What is left for one element after `used` bytes and `overhead` bytes of length prefixes.
fn remaining(limit: usize, used: usize, overhead: usize) -> usize {
    limit.saturating_sub(used).saturating_sub(overhead)
}

/// Encodes `v` onto `out`. `limit` is the most bytes `out` may reach: every part checks it before
/// it copies, and aggregates check the running total after each element, so an oversized value
/// fails as soon as the budget is spent. The work is bounded by `limit` (times the nesting depth,
/// since nested elements are encoded into a temporary buffer first), never by how many times a
/// borrowed buffer is repeated in the input.
fn encode_value(v: &Value<'_>, out: &mut Vec<u8>, limit: usize) -> Result<(), CanonError> {
    match v {
        Value::Bool(b) => out.push(u8::from(*b)),
        Value::U32(n) => out.extend_from_slice(&n.to_be_bytes()),
        Value::U64(n) => out.extend_from_slice(&n.to_be_bytes()),
        Value::I64(n) => out.extend_from_slice(&n.to_be_bytes()),
        Value::Bytes(b) => put_raw(out, b, limit)?,
        Value::Str(s) => put_raw(out, s.as_bytes(), limit)?,
        Value::Uuid(u) => out.extend_from_slice(u.as_bytes()),
        Value::Digest(d) => out.extend_from_slice(&d[..]),
        Value::Record(r) => put_raw(out, &r.bytes, limit)?,
        Value::List(items) => {
            put_count(out, items.len(), limit)?;
            for item in items {
                let mut elem = Vec::new();
                encode_value(item, &mut elem, remaining(limit, out.len(), 4))?;
                put_elem(out, &elem, limit)?;
            }
        }
        Value::Set(items) => {
            // count, then `len elem` per element; the total does not depend on the order, so it
            // is checked here, before sorting.
            let mut used = out.len().saturating_add(4);
            let mut elems = Vec::with_capacity(items.len());
            for item in items {
                let mut elem = Vec::new();
                encode_value(item, &mut elem, remaining(limit, used, 4))?;
                used = used.saturating_add(4).saturating_add(elem.len());
                if used > limit {
                    return Err(CanonError::TooLarge);
                }
                elems.push(elem);
            }
            elems.sort_unstable();
            if elems.windows(2).any(|w| w[0] == w[1]) {
                return Err(CanonError::DuplicateElement);
            }
            put_count(out, elems.len(), limit)?;
            for elem in &elems {
                put_elem(out, elem, limit)?;
            }
        }
        Value::Map(entries) => {
            let mut used = out.len().saturating_add(4);
            let mut pairs = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                let (mut kb, mut vb) = (Vec::new(), Vec::new());
                encode_value(k, &mut kb, remaining(limit, used, 8))?;
                encode_value(
                    v,
                    &mut vb,
                    remaining(limit, used, 8).saturating_sub(kb.len()),
                )?;
                used = used
                    .saturating_add(8)
                    .saturating_add(kb.len())
                    .saturating_add(vb.len());
                if used > limit {
                    return Err(CanonError::TooLarge);
                }
                pairs.push((kb, vb));
            }
            pairs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            if pairs.windows(2).any(|w| w[0].0 == w[1].0) {
                return Err(CanonError::DuplicateKey);
            }
            put_count(out, pairs.len(), limit)?;
            for (k, v) in &pairs {
                put_elem(out, k, limit)?;
                put_elem(out, v, limit)?;
            }
        }
        Value::Json(j) => encode_json(j, out, limit)?,
    }
    check_len(out, limit)
}

/// Appends raw bytes, refusing before copying anything that would pass `limit`.
fn put_raw(out: &mut Vec<u8>, bytes: &[u8], limit: usize) -> Result<(), CanonError> {
    if out.len().saturating_add(bytes.len()) > limit {
        return Err(CanonError::TooLarge);
    }
    out.extend_from_slice(bytes);
    Ok(())
}

/// Appends `len:u32be bytes`, refusing before copying anything that would pass `limit`.
fn put_elem(out: &mut Vec<u8>, elem: &[u8], limit: usize) -> Result<(), CanonError> {
    if out.len().saturating_add(4).saturating_add(elem.len()) > limit {
        return Err(CanonError::TooLarge);
    }
    put_len(out, elem.len());
    out.extend_from_slice(elem);
    Ok(())
}

/// JSON tags of the `jv` encoding (spec 00 §10.2).
mod jv {
    pub(super) const NULL: u8 = 0x00;
    pub(super) const FALSE: u8 = 0x01;
    pub(super) const TRUE: u8 = 0x02;
    pub(super) const I64: u8 = 0x03;
    pub(super) const U64: u8 = 0x04;
    pub(super) const F64: u8 = 0x05;
    pub(super) const STRING: u8 = 0x06;
    pub(super) const ARRAY: u8 = 0x07;
    pub(super) const OBJECT: u8 = 0x08;
}

/// Appends the `jv` encoding of `v` to `out`, never letting `out` pass `limit` (see
/// [`encode_value`]).
fn encode_json(v: &serde_json::Value, out: &mut Vec<u8>, limit: usize) -> Result<(), CanonError> {
    use serde_json::Value as J;
    match v {
        J::Null => out.push(jv::NULL),
        J::Bool(false) => out.push(jv::FALSE),
        J::Bool(true) => out.push(jv::TRUE),
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push(jv::I64);
                out.extend_from_slice(&i.to_be_bytes());
            } else if let Some(u) = n.as_u64() {
                out.push(jv::U64);
                out.extend_from_slice(&u.to_be_bytes());
            } else {
                let f = n.as_f64().ok_or(CanonError::BadNumber)?;
                // -0.0 is encoded as +0.0 (`-0.0 == 0.0` is true).
                let f = if f == 0.0 { 0.0 } else { f };
                out.push(jv::F64);
                out.extend_from_slice(&f.to_bits().to_be_bytes());
            }
        }
        J::String(s) => {
            out.push(jv::STRING);
            put_elem(out, s.as_bytes(), limit)?;
        }
        J::Array(items) => {
            out.push(jv::ARRAY);
            put_count(out, items.len(), limit)?;
            for item in items {
                encode_json(item, out, limit)?;
            }
        }
        J::Object(map) => {
            out.push(jv::OBJECT);
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            put_count(out, entries.len(), limit)?;
            for (key, value) in entries {
                put_elem(out, key.as_bytes(), limit)?;
                encode_json(value, out, limit)?;
            }
        }
    }
    check_len(out, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    /// Reads `testdata/canon/<name>.hex`: `#` comment lines (one of them `# sha256 <hex>`), then
    /// the encoding as hex on the remaining lines.
    fn vector(name: &str) -> (Vec<u8>, Option<String>) {
        let path = format!("{}/testdata/canon/{name}.hex", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        let mut hex = String::new();
        let mut sha = None;
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("# sha256 ") {
                sha = Some(rest.trim().to_owned());
            } else if !line.starts_with('#') {
                hex.push_str(line);
            }
        }
        let hex = hex.to_ascii_lowercase();
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        (bytes, sha)
    }

    fn check_vector(name: &str, bytes: &[u8], len: usize) {
        let (expected, sha) = vector(name);
        assert_eq!(bytes, expected.as_slice(), "{name} bytes");
        assert_eq!(bytes.len(), len, "{name} length");
        assert_eq!(
            crate::hex::encode(&sha256(bytes)),
            sha.unwrap(),
            "{name} sha256"
        );
    }

    fn v2_encoder(with_field_4: bool) -> Encoder {
        let mut e = Encoder::new("test.fields").unwrap();
        e.field(1, Value::U64(1))
            .unwrap()
            .field(2, Value::Str("a"))
            .unwrap()
            .field(3, Value::Bool(true))
            .unwrap()
            .opt_field(4, with_field_4.then_some(Value::Bytes(&[])))
            .unwrap();
        e
    }

    fn json_doc(v: &serde_json::Value) -> Vec<u8> {
        let mut e = Encoder::new("test.json").unwrap();
        e.field(1, Value::Json(v)).unwrap();
        e.finish()
    }

    fn set_doc(items: Vec<Value<'_>>) -> Result<Vec<u8>, CanonError> {
        let mut e = Encoder::new("test.set")?;
        e.field(1, Value::Set(items))?;
        Ok(e.finish())
    }

    #[test]
    fn v1_empty() {
        let bytes = Encoder::new("test.empty").unwrap().finish();
        check_vector("v1", &bytes, 20);
    }

    #[test]
    fn v2_fields() {
        check_vector("v2", &v2_encoder(true).finish(), 51);
    }

    #[test]
    fn v3_omitted_field() {
        let v3 = v2_encoder(false).finish();
        check_vector("v3", &v3, 46);
        assert_ne!(v3, v2_encoder(true).finish());
    }

    #[test]
    fn v4_json_key_order_independent() {
        let a = json_doc(&json!({"b": 1, "a": [true, null]}));
        check_vector("v4", &a, 55);
        let b = json_doc(&json!({"a": [true, null], "b": 1}));
        assert_eq!(a, b);
    }

    #[test]
    fn v5_set_order_independent() {
        let a = set_doc(vec![Value::Str("b"), Value::Str("a")]).unwrap();
        check_vector("v5", &a, 37);
        let b = set_doc(vec![Value::Str("a"), Value::Str("b")]).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn digest_of_canonical_type() {
        struct Empty;
        impl Canonical for Empty {
            const DOMAIN: &'static str = "test.empty";
            fn encode(&self, _: &mut Encoder) -> Result<(), CanonError> {
                Ok(())
            }
        }
        let (bytes, sha) = vector("v1");
        assert_eq!(to_bytes(&Empty).unwrap(), bytes);
        assert_eq!(crate::hex::encode(&digest(&Empty).unwrap()), sha.unwrap());

        struct BadDomain;
        impl Canonical for BadDomain {
            const DOMAIN: &'static str = "Bad";
            fn encode(&self, _: &mut Encoder) -> Result<(), CanonError> {
                Ok(())
            }
        }
        assert_eq!(digest(&BadDomain), Err(CanonError::BadDomain));
    }

    #[test]
    fn error_vectors() {
        let mut e = Encoder::new("test.order").unwrap();
        e.field(2, Value::U32(0)).unwrap();
        assert_eq!(
            e.field(1, Value::U32(0)).unwrap_err(),
            CanonError::TagOrder { prev: 2, next: 1 }
        );
        assert_eq!(
            e.field(2, Value::U32(0)).unwrap_err(),
            CanonError::TagOrder { prev: 2, next: 2 }
        );
        assert_eq!(
            e.opt_field(2, None).unwrap_err(),
            CanonError::TagOrder { prev: 2, next: 2 }
        );
        assert_eq!(
            e.field(0, Value::U32(0)).unwrap_err(),
            CanonError::ReservedTag
        );
        assert_eq!(e.opt_field(0, None).unwrap_err(), CanonError::ReservedTag);

        for bad in ["", "Test", &"a".repeat(65), "a b", "ä"] {
            assert_eq!(
                Encoder::new(bad).unwrap_err(),
                CanonError::BadDomain,
                "{bad:?}"
            );
            assert!(!is_valid_domain(bad));
        }
        assert!(is_valid_domain(&"a".repeat(64)));
        assert!(is_valid_domain("daromadar.audit-entry_v1.0"));

        assert_eq!(
            set_doc(vec![Value::Str("a"), Value::Str("a")]).unwrap_err(),
            CanonError::DuplicateElement
        );

        let (v1, _) = vector("v1");
        assert_eq!(decode(&v1[..v1.len() - 1]), Err(CanonError::Truncated));
        let mut bad_magic = v1.clone();
        bad_magic[0] ^= 0xff;
        assert_eq!(decode(&bad_magic), Err(CanonError::BadMagic));
        let mut bad_version = v1.clone();
        bad_version[4] = 0x02;
        assert_eq!(decode(&bad_version), Err(CanonError::UnsupportedVersion(2)));
    }

    #[test]
    fn decode_framing_errors() {
        assert_eq!(decode(b""), Err(CanonError::Truncated));
        assert_eq!(decode(b"DR"), Err(CanonError::Truncated));
        assert_eq!(decode(b"DRCN"), Err(CanonError::Truncated));
        assert_eq!(decode(b"DX"), Err(CanonError::BadMagic));
        assert_eq!(decode(b"DRCN\x01"), Err(CanonError::Truncated));
        // first field is not the domain label
        assert_eq!(
            decode(b"DRCN\x01\x01\x00\x00\x00\x01a"),
            Err(CanonError::BadDomain)
        );
        // domain label is not UTF-8 / not valid
        assert_eq!(
            decode(b"DRCN\x01\x00\x00\x00\x00\x01\xff"),
            Err(CanonError::BadDomain)
        );
        assert_eq!(
            decode(b"DRCN\x01\x00\x00\x00\x00\x01A"),
            Err(CanonError::BadDomain)
        );
        let base = Encoder::new("t").unwrap().finish();
        let with = |tail: &[u8]| [base.as_slice(), tail].concat();
        assert_eq!(
            decode(&with(b"\x00\x00\x00\x00\x00")),
            Err(CanonError::ReservedTag)
        );
        assert_eq!(
            decode(&with(b"\x02\x00\x00\x00\x00\x01\x00\x00\x00\x00")),
            Err(CanonError::TagOrder { prev: 2, next: 1 })
        );
        assert_eq!(
            decode(&with(b"\x01\x00\x00\x00\x05ab")),
            Err(CanonError::Truncated)
        );
        assert_eq!(decode(&with(b"\x01\x00")), Err(CanonError::Truncated));
        assert_eq!(decode(&vec![0u8; MAX_LEN + 1]), Err(CanonError::TooLarge));
        assert_eq!(
            decode_record(&vec![0u8; MAX_LEN + 1]),
            Err(CanonError::TooLarge)
        );
    }

    #[test]
    fn value_encodings() {
        let uuid = uuid::Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
        let digest = [7u8; 32];
        let inner = {
            let mut r = Encoder::new("test.inner").unwrap();
            r.field(1, Value::I64(-1)).unwrap();
            r.finish_record()
        };
        let mut e = Encoder::new("test.values").unwrap();
        e.field(1, Value::Bool(false))
            .unwrap()
            .field(2, Value::U32(0x0102_0304))
            .unwrap()
            .field(3, Value::I64(-2))
            .unwrap()
            .field(4, Value::Uuid(uuid))
            .unwrap()
            .field(5, Value::Digest(&digest))
            .unwrap()
            .field(6, Value::Record(inner.clone()))
            .unwrap()
            .field(7, Value::List(vec![Value::Str("b"), Value::Str("a")]))
            .unwrap()
            .field(
                8,
                Value::Map(vec![
                    (Value::Str("z"), Value::U32(1)),
                    (Value::Str("a"), Value::Bool(true)),
                ]),
            )
            .unwrap();
        let d = decode(&e.finish()).unwrap();
        assert_eq!(d.domain, "test.values");
        assert_eq!(d.field(1), Some(&[0u8][..]));
        assert_eq!(d.field(2), Some(&[1u8, 2, 3, 4][..]));
        assert_eq!(d.field(3), Some(&(-2i64).to_be_bytes()[..]));
        assert_eq!(d.field(4), Some(&uuid.as_bytes()[..]));
        assert_eq!(d.field(5), Some(&digest[..]));
        assert_eq!(d.field(6), Some(inner.as_bytes()));
        let nested = inner.decode().unwrap();
        assert_eq!(nested.domain, "test.inner");
        assert_eq!(nested.field(1), Some(&(-1i64).to_be_bytes()[..]));
        assert_eq!(inner.clone().into_bytes(), inner.as_bytes());
        // List keeps order: count 2, "b", "a"
        assert_eq!(d.field(7), Some(&b"\0\0\0\x02\0\0\0\x01b\0\0\0\x01a"[..]));
        // Map sorted by key: "a" -> true, "z" -> 1
        assert_eq!(
            d.field(8),
            Some(&b"\0\0\0\x02\0\0\0\x01a\0\0\0\x01\x01\0\0\0\x01z\0\0\0\x04\0\0\0\x01"[..])
        );
        assert_eq!(d.field(9), None);
    }

    #[test]
    fn map_is_order_independent_and_rejects_duplicates() {
        let enc = |entries: Vec<(Value<'static>, Value<'static>)>| {
            let mut e = Encoder::new("test.map").unwrap();
            e.field(1, Value::Map(entries)).map(|_| ())?;
            Ok::<_, CanonError>(e.finish())
        };
        let a = enc(vec![
            (Value::U32(2), Value::Str("x")),
            (Value::U32(1), Value::Str("y")),
        ])
        .unwrap();
        let b = enc(vec![
            (Value::U32(1), Value::Str("y")),
            (Value::U32(2), Value::Str("x")),
        ])
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(
            enc(vec![
                (Value::U32(1), Value::Str("x")),
                (Value::U32(1), Value::Str("y")),
            ])
            .unwrap_err(),
            CanonError::DuplicateKey
        );
    }

    #[test]
    fn set_prefix_sorts_first() {
        let doc = set_doc(vec![Value::Bytes(b"ab"), Value::Bytes(b"a")]).unwrap();
        let d = decode(&doc).unwrap();
        assert_eq!(d.field(1), Some(&b"\0\0\0\x02\0\0\0\x01a\0\0\0\x02ab"[..]));
    }

    fn json_value(v: &serde_json::Value) -> Vec<u8> {
        decode(&json_doc(v)).unwrap().field(1).unwrap().to_vec()
    }

    #[test]
    fn json_number_tags() {
        assert_eq!(
            json_value(&json!(-5)),
            [&[0x03][..], &(-5i64).to_be_bytes()].concat()
        );
        assert_eq!(
            json_value(&json!(5)),
            [&[0x03][..], &5i64.to_be_bytes()].concat()
        );
        assert_eq!(
            json_value(&json!(u64::MAX)),
            [&[0x04][..], &u64::MAX.to_be_bytes()].concat()
        );
        assert_eq!(
            json_value(&json!(1.5)),
            [&[0x05][..], &1.5f64.to_bits().to_be_bytes()].concat()
        );
    }

    #[test]
    fn json_negative_zero_is_zero() {
        let neg: serde_json::Value = serde_json::from_str("-0.0").unwrap();
        assert_eq!(json_value(&neg), json_value(&json!(0.0)));
        assert_eq!(json_value(&neg), [&[0x05][..], &[0u8; 8]].concat());
    }

    #[test]
    fn json_scalars_strings_arrays() {
        assert_eq!(json_value(&json!(null)), [0x00]);
        assert_eq!(json_value(&json!(false)), [0x01]);
        assert_eq!(json_value(&json!(true)), [0x02]);
        assert_eq!(json_value(&json!("hé")), b"\x06\0\0\0\x03h\xc3\xa9");
        assert_eq!(json_value(&json!([1, "a"])).len(), 1 + 4 + 9 + 6);
        assert_eq!(json_value(&json!({})), b"\x08\0\0\0\0");
    }

    #[test]
    fn json_object_keys_sorted_by_bytes() {
        // "B" (0x42) sorts before "a" (0x61), and "a" before "ab".
        let v = json!({"ab": 1, "a": 2, "B": 3});
        let bytes = json_value(&v);
        let keys: Vec<u8> = vec![b'B', b'a', b'a'];
        let mut found = Vec::new();
        let mut i = 5;
        while i < bytes.len() {
            let klen = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
            found.push(bytes[i + 4]);
            i += 4 + klen + 9;
        }
        assert_eq!(found, keys);
    }

    #[test]
    fn too_large() {
        // A value that fits on its own but not after the header and domain field.
        let big = vec![0u8; MAX_LEN - 8];
        let mut e = Encoder::new("test.big").unwrap();
        assert_eq!(
            e.field(1, Value::Bytes(&big)).unwrap_err(),
            CanonError::TooLarge
        );
        // the failed field changed nothing
        assert!(e.field(1, Value::Bytes(b"ok")).is_ok());

        let over = vec![0u8; MAX_LEN + 1];
        for v in [
            Value::Bytes(&over),
            Value::List(vec![Value::Bytes(&over)]),
            Value::Set(vec![Value::Bytes(&over)]),
            Value::Map(vec![(Value::Bytes(b"k"), Value::Bytes(&over))]),
        ] {
            assert_eq!(
                encode_value(&v, &mut Vec::new(), MAX_LEN),
                Err(CanonError::TooLarge)
            );
        }
        let s = String::from_utf8(vec![b'x'; MAX_LEN]).unwrap();
        assert_eq!(
            encode_value(&Value::Str(&s), &mut vec![0], MAX_LEN),
            Err(CanonError::TooLarge)
        );
        let json = serde_json::Value::String(s);
        assert_eq!(
            encode_value(&Value::Json(&json), &mut Vec::new(), MAX_LEN),
            Err(CanonError::TooLarge)
        );
        let mut out = vec![0u8; MAX_LEN - 3];
        assert_eq!(put_elem(&mut out, b"", MAX_LEN), Err(CanonError::TooLarge));
        assert_eq!(out.len(), MAX_LEN - 3, "nothing appended");
        assert_eq!(
            put_count(&mut Vec::new(), MAX_LEN + 1, MAX_LEN),
            Err(CanonError::TooLarge)
        );
        let mut full = vec![0u8; MAX_LEN];
        assert_eq!(check_len(&full, MAX_LEN), Ok(()));
        full.push(0);
        assert_eq!(check_len(&full, MAX_LEN), Err(CanonError::TooLarge));
        assert_eq!(
            put_count(&mut vec![0u8; 7], 0, 10),
            Err(CanonError::TooLarge)
        );
    }

    fn field_1(v: Value<'_>) -> Result<Vec<u8>, CanonError> {
        let mut e = Encoder::new("test.budget")?;
        e.field(1, v)?;
        Ok(e.finish())
    }

    fn dup_set() -> Value<'static> {
        Value::Set(vec![Value::Str("a"), Value::Str("a")])
    }

    /// The running total of a map is checked after each entry, so the third entry (which would
    /// fail with DuplicateElement) is never encoded and the second big value is never copied.
    #[test]
    fn map_budget_stops_before_later_entries() {
        let big = vec![0u8; MAX_LEN / 2];
        let map = Value::Map(vec![
            (Value::U64(0), Value::Bytes(&big)),
            (Value::U64(1), Value::Bytes(&big)),
            (Value::U64(2), dup_set()),
        ]);
        assert_eq!(field_1(map), Err(CanonError::TooLarge));
        // the same entries, small, still report the duplicate
        let map = Value::Map(vec![
            (Value::U64(0), Value::Bytes(b"x")),
            (Value::U64(2), dup_set()),
        ]);
        assert_eq!(field_1(map), Err(CanonError::DuplicateElement));
    }

    #[test]
    fn set_budget_stops_before_later_elements() {
        let big = vec![0u8; MAX_LEN / 2];
        let set = Value::Set(vec![
            Value::List(vec![Value::U64(0), Value::Bytes(&big)]),
            Value::List(vec![Value::U64(1), Value::Bytes(&big)]),
            dup_set(),
        ]);
        assert_eq!(field_1(set), Err(CanonError::TooLarge));
        // Json values borrow too; repeating one is bounded the same way
        let json = serde_json::Value::String(String::from_utf8(big).unwrap());
        let set = Value::Set(vec![
            Value::List(vec![Value::U64(0), Value::Json(&json)]),
            Value::List(vec![Value::U64(1), Value::Json(&json)]),
            dup_set(),
        ]);
        assert_eq!(field_1(set), Err(CanonError::TooLarge));
    }

    #[test]
    fn budget_covers_counts_and_empty_elements() {
        // with no room for the count or for an element's length prefix, even empty parts fail
        for v in [
            Value::List(vec![]),
            Value::Set(vec![Value::Bytes(b"")]),
            Value::Map(vec![(Value::Bytes(b""), Value::Bytes(b""))]),
        ] {
            assert_eq!(
                encode_value(&v, &mut Vec::new(), 3),
                Err(CanonError::TooLarge)
            );
        }
        assert_eq!(
            encode_value(
                &Value::Set(vec![Value::Bytes(b""), Value::Bytes(b"x")]),
                &mut Vec::new(),
                12
            ),
            Err(CanonError::TooLarge)
        );
        let mut out = Vec::new();
        encode_value(
            &Value::Set(vec![Value::Bytes(b""), Value::Bytes(b"x")]),
            &mut out,
            13,
        )
        .unwrap();
        assert_eq!(out, b"\0\0\0\x02\0\0\0\0\0\0\0\x01x");
        let inner = Encoder::new("t").unwrap().finish_record();
        assert_eq!(
            encode_value(&Value::Record(inner.clone()), &mut Vec::new(), 5),
            Err(CanonError::TooLarge)
        );
        let json = json!([[1], {"k": "v"}]);
        let mut out = Vec::new();
        encode_value(&Value::Json(&json), &mut out, MAX_LEN).unwrap();
        let exact = out.len();
        assert!(encode_value(&Value::Json(&json), &mut Vec::new(), exact).is_ok());
        assert_eq!(
            encode_value(&Value::Json(&json), &mut Vec::new(), exact - 1),
            Err(CanonError::TooLarge)
        );
    }

    #[test]
    fn error_messages() {
        assert_eq!(
            CanonError::TagOrder { prev: 2, next: 1 }.to_string(),
            "tag order: 1 after 2"
        );
        assert_eq!(
            CanonError::UnsupportedVersion(2).to_string(),
            "unsupported version 2"
        );
        assert!(CanonError::BadNumber.to_string().contains("JSON number"));
    }

    fn fields_strategy() -> impl Strategy<Value = Vec<(u8, Vec<u8>)>> {
        prop::collection::vec((1u8..=255, prop::collection::vec(any::<u8>(), 0..16)), 0..8)
            .prop_map(|mut v| {
                v.sort_by_key(|(t, _)| *t);
                v.dedup_by_key(|(t, _)| *t);
                v
            })
    }

    fn encode_fields(fields: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut e = Encoder::new("test.prop").unwrap();
        for (tag, value) in fields {
            e.field(*tag, Value::Bytes(value)).unwrap();
        }
        e.finish()
    }

    /// Slow tier (spec 11 §5.1): copies 16 MiB buffers several times.
    mod slow {
        use super::super::*;

        #[test]
        fn encoding_of_exactly_max_len_is_accepted() {
            let domain = "test.big";
            let header = HEADER_LEN + FIELD_HEADER_LEN + domain.len() + FIELD_HEADER_LEN;
            let just = vec![0u8; MAX_LEN - header];
            let mut e = Encoder::new(domain).unwrap();
            e.field(1, Value::Bytes(&just)).unwrap();
            let bytes = e.finish();
            assert_eq!(bytes.len(), MAX_LEN);
            assert_eq!(decode(&bytes).unwrap().field(1).unwrap().len(), just.len());
            let mut e = Encoder::new(domain).unwrap();
            let one_more = vec![0u8; MAX_LEN - header + 1];
            assert_eq!(
                e.field(1, Value::Bytes(&one_more)).unwrap_err(),
                CanonError::TooLarge
            );
        }

        /// The budget left after earlier fields reaches nested map entries.
        #[test]
        fn nested_budget_follows_earlier_fields() {
            let domain = "test.big";
            let header = HEADER_LEN + FIELD_HEADER_LEN + domain.len() + FIELD_HEADER_LEN;
            let first = vec![0u8; MAX_LEN - header - 64];
            let mut e = Encoder::new(domain).unwrap();
            e.field(1, Value::Bytes(&first)).unwrap();
            let hundred = [0u8; 100];
            let dup = Value::Set(vec![Value::Str("a"), Value::Str("a")]);
            let map = Value::Map(vec![
                (Value::U64(0), Value::Bytes(&hundred)),
                (Value::U64(1), dup),
            ]);
            assert_eq!(e.field(2, map).unwrap_err(), CanonError::TooLarge);
            // 59 bytes are left for field 2's value: count 4 + klen 4 + k 8 + vlen 4 + v 39
            let small = [0u8; 39];
            let fits = Value::Map(vec![(Value::U64(0), Value::Bytes(&small))]);
            let mut ok = e.clone();
            ok.field(2, fits).unwrap();
            assert_eq!(ok.finish().len(), MAX_LEN);
            let over = [0u8; 40];
            let map = Value::Map(vec![(Value::U64(0), Value::Bytes(&over))]);
            assert_eq!(e.field(2, map).unwrap_err(), CanonError::TooLarge);
        }

        /// A map whose encoding makes the whole document exactly MAX_LEN is accepted; one byte
        /// more is TooLarge.
        #[test]
        fn map_of_exactly_max_len_is_accepted() {
            let domain = "test.big";
            let header = HEADER_LEN + FIELD_HEADER_LEN + domain.len() + FIELD_HEADER_LEN;
            // count 4, then two entries of klen 4 + k 8 + vlen 4 + v
            let room = MAX_LEN - header - 4 - 2 * (4 + 8 + 4);
            let a = vec![1u8; room / 2];
            let b = vec![2u8; room - room / 2];
            let mut e = Encoder::new(domain).unwrap();
            e.field(
                1,
                Value::Map(vec![
                    (Value::U64(1), Value::Bytes(&b)),
                    (Value::U64(0), Value::Bytes(&a)),
                ]),
            )
            .unwrap();
            let bytes = e.finish();
            assert_eq!(bytes.len(), MAX_LEN);
            assert_eq!(
                decode(&bytes).unwrap().field(1).unwrap().len(),
                MAX_LEN - header
            );
            let b = vec![2u8; room - room / 2 + 1];
            let mut e = Encoder::new(domain).unwrap();
            assert_eq!(
                e.field(
                    1,
                    Value::Map(vec![
                        (Value::U64(0), Value::Bytes(&a)),
                        (Value::U64(1), Value::Bytes(&b)),
                    ]),
                )
                .unwrap_err(),
                CanonError::TooLarge
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]
        #[test]
        fn decode_returns_written_fields(fields in fields_strategy()) {
            let d = decode(&encode_fields(&fields)).unwrap();
            prop_assert_eq!(d.domain, "test.prop");
            prop_assert_eq!(d.fields, fields);
        }

        #[test]
        fn distinct_field_lists_give_distinct_bytes(a in fields_strategy(), b in fields_strategy()) {
            prop_assume!(a != b);
            prop_assert_ne!(encode_fields(&a), encode_fields(&b));
        }

        /// Set, Map and JSON object bytes do not depend on input order, and their size matches
        /// the layout (the running budget total equals the bytes written).
        #[test]
        fn aggregates_are_permutation_invariant(
            items in prop::collection::btree_set(prop::collection::vec(any::<u8>(), 0..12), 0..8),
            rotate in 0usize..8,
        ) {
            let items: Vec<Vec<u8>> = items.into_iter().collect();
            let mut shuffled = items.clone();
            if !shuffled.is_empty() {
                let n = rotate % shuffled.len();
                shuffled.rotate_left(n);
                shuffled.reverse();
            }
            let set = |v: &[Vec<u8>]| field_1(Value::Set(v.iter().map(|b| Value::Bytes(b)).collect()));
            let a = set(&items).unwrap();
            prop_assert_eq!(&a, &set(&shuffled).unwrap());
            let body: usize = items.iter().map(|b| 4 + b.len()).sum();
            prop_assert_eq!(decode(&a).unwrap().field(1).unwrap().len(), 4 + body);

            let map = |v: &[Vec<u8>]| {
                field_1(Value::Map(
                    v.iter().map(|b| (Value::Bytes(b), Value::Bool(b.is_empty()))).collect(),
                ))
            };
            prop_assert_eq!(map(&items).unwrap(), map(&shuffled).unwrap());

            let object = |v: &[Vec<u8>]| {
                let obj: serde_json::Map<String, serde_json::Value> = v
                    .iter()
                    .map(|b| (crate::hex::encode(b), json!(b.len())))
                    .collect();
                json_doc(&serde_json::Value::Object(obj))
            };
            prop_assert_eq!(object(&items), object(&shuffled));
        }
    }
}
