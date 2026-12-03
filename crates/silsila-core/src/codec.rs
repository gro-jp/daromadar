//! The value codec of spec 03 §10.2, shared with `silsila-redb` so it is unit-tested here.
//!
//! A record is `magic b"SL" ‖ codec_version u8 (= 1) ‖ record_type u8`, then fields as `tag u8 ‖ len u32 BE ‖
//! bytes` in ascending tag order. Integers are big-endian and fixed width, strings UTF-8, an absent `Option` is an
//! omitted field, a map is repeated `(key, value)` field pairs of one tag sorted by key, `F64` is its IEEE-754 bits
//! and `Confidence` its `f32` bits. Decoding accepts only that canonical form: an unknown tag, a field out of
//! order, a duplicate, a map out of key order, a truncated field or trailing bytes is `StoreError::Corrupt`, a
//! codec version other than 1 is `StoreError::UnsupportedFormat`. Error messages name tags, never values.

use std::collections::BTreeMap;

use crate::error::StoreError;
use crate::model::{
    Cardinality, Confidence, EpochMs, F64, FactObject, FactVersionBody, FactVersionId, Interval,
    Literal, NamespaceId, NamespaceName, NamespaceRecord, NodeId, NodeKey, NodeKind, NodeRecord,
    PredicateDef, PredicateName, Provenance, RedactionMark, Rev, RevisionInfo, RevisionKind,
    ValueType, VersionCause,
};

/// The two magic bytes of every record.
pub const MAGIC: [u8; 2] = *b"SL";
/// The codec version this build writes and reads.
pub const CODEC_VERSION: u8 = 1;

/// A record type the codec can encode.
pub trait Record: Sized {
    /// The `record_type` byte.
    const TYPE: u8;
    /// Writes the fields in ascending tag order.
    fn write_fields(&self, w: &mut Writer);
    /// Reads the fields.
    ///
    /// # Errors
    ///
    /// `StoreError::Corrupt` for a value the model rejects or a missing field.
    fn read_fields(r: &mut Reader<'_>) -> Result<Self, StoreError>;
}

/// Encodes `rec` canonically: the same value always gives the same bytes.
#[must_use]
pub fn encode<R: Record>(rec: &R) -> Vec<u8> {
    let mut w = Writer {
        buf: vec![MAGIC[0], MAGIC[1], CODEC_VERSION, R::TYPE],
    };
    rec.write_fields(&mut w);
    w.buf
}

/// Decodes a record written by [`encode`].
///
/// # Errors
///
/// `StoreError::UnsupportedFormat` for another codec version; `StoreError::Corrupt` for anything that is not the
/// canonical encoding of a valid `R`.
pub fn decode<R: Record>(bytes: &[u8]) -> Result<R, StoreError> {
    let [m0, m1, version, kind, rest @ ..] = bytes else {
        return Err(corrupt("short header"));
    };
    if [*m0, *m1] != MAGIC {
        return Err(corrupt("bad magic"));
    }
    if *version != CODEC_VERSION {
        return Err(StoreError::UnsupportedFormat(u32::from(*version)));
    }
    if *kind != R::TYPE {
        return Err(corrupt(&format!(
            "record type {kind}, expected {}",
            R::TYPE
        )));
    }
    let mut r = Reader::parse(rest)?;
    let rec = R::read_fields(&mut r)?;
    r.finish()?;
    Ok(rec)
}

fn corrupt(what: &str) -> StoreError {
    StoreError::Corrupt(format!("codec: {what}"))
}

/// Field writer.
#[derive(Debug)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn field(&mut self, tag: u8, bytes: &[u8]) {
        self.buf.push(tag);
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        self.buf.extend_from_slice(&len.to_be_bytes());
        self.buf.extend_from_slice(bytes);
    }

    fn u8(&mut self, tag: u8, v: u8) {
        self.field(tag, &[v]);
    }

    fn u32(&mut self, tag: u8, v: u32) {
        self.field(tag, &v.to_be_bytes());
    }

    fn u64(&mut self, tag: u8, v: u64) {
        self.field(tag, &v.to_be_bytes());
    }

    fn i64(&mut self, tag: u8, v: i64) {
        self.field(tag, &v.to_be_bytes());
    }

    fn str(&mut self, tag: u8, v: &str) {
        self.field(tag, v.as_bytes());
    }

    fn uuid(&mut self, tag: u8, v: uuid::Uuid) {
        self.field(tag, v.as_bytes());
    }

    fn map(&mut self, tag: u8, m: &BTreeMap<String, String>) {
        for (k, v) in m {
            self.str(tag, k);
            self.str(tag, v);
        }
    }
}

/// Field reader over one record's fields, checked for canonical order.
#[derive(Debug)]
pub struct Reader<'a> {
    fields: Vec<(u8, &'a [u8])>,
    pos: usize,
}

impl<'a> Reader<'a> {
    fn parse(mut rest: &'a [u8]) -> Result<Self, StoreError> {
        let mut fields = Vec::new();
        while let [tag, l0, l1, l2, l3, tail @ ..] = rest {
            let len = usize::try_from(u32::from_be_bytes([*l0, *l1, *l2, *l3]))
                .map_err(|_| corrupt("field length"))?;
            if tail.len() < len {
                return Err(corrupt(&format!("field {tag} truncated")));
            }
            if fields.last().is_some_and(|(t, _)| *t > *tag) {
                return Err(corrupt(&format!("field {tag} out of order")));
            }
            fields.push((*tag, &tail[..len]));
            rest = &tail[len..];
        }
        if !rest.is_empty() {
            return Err(corrupt("truncated field header"));
        }
        Ok(Self { fields, pos: 0 })
    }

    /// Every field read: anything left is an unknown tag (or a duplicate).
    fn finish(&self) -> Result<(), StoreError> {
        match self.fields.get(self.pos) {
            None => Ok(()),
            Some((tag, _)) => Err(corrupt(&format!("unknown or repeated field {tag}"))),
        }
    }

    /// The next field if it has `tag`.
    fn opt(&mut self, tag: u8) -> Option<&'a [u8]> {
        match self.fields.get(self.pos) {
            Some((t, b)) if *t == tag => {
                self.pos += 1;
                Some(*b)
            }
            _ => None,
        }
    }

    fn req(&mut self, tag: u8) -> Result<&'a [u8], StoreError> {
        self.opt(tag)
            .ok_or_else(|| corrupt(&format!("field {tag} missing")))
    }

    fn fixed<const N: usize>(tag: u8, b: &[u8]) -> Result<[u8; N], StoreError> {
        <[u8; N]>::try_from(b).map_err(|_| corrupt(&format!("field {tag} has the wrong width")))
    }

    fn u8(&mut self, tag: u8) -> Result<u8, StoreError> {
        Ok(Self::fixed::<1>(tag, self.req(tag)?)?[0])
    }

    fn bool(&mut self, tag: u8) -> Result<bool, StoreError> {
        match self.u8(tag)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(corrupt(&format!("field {tag} is not a bool"))),
        }
    }

    fn u32(&mut self, tag: u8) -> Result<u32, StoreError> {
        Ok(u32::from_be_bytes(Self::fixed(tag, self.req(tag)?)?))
    }

    fn u64(&mut self, tag: u8) -> Result<u64, StoreError> {
        Ok(u64::from_be_bytes(Self::fixed(tag, self.req(tag)?)?))
    }

    fn opt_u64(&mut self, tag: u8) -> Result<Option<u64>, StoreError> {
        self.opt(tag)
            .map(|b| Ok(u64::from_be_bytes(Self::fixed(tag, b)?)))
            .transpose()
    }

    fn i64(&mut self, tag: u8) -> Result<i64, StoreError> {
        Ok(i64::from_be_bytes(Self::fixed(tag, self.req(tag)?)?))
    }

    fn opt_i64(&mut self, tag: u8) -> Result<Option<i64>, StoreError> {
        self.opt(tag)
            .map(|b| Ok(i64::from_be_bytes(Self::fixed(tag, b)?)))
            .transpose()
    }

    fn text(tag: u8, b: &[u8]) -> Result<String, StoreError> {
        String::from_utf8(b.to_vec()).map_err(|_| corrupt(&format!("field {tag} is not UTF-8")))
    }

    fn str(&mut self, tag: u8) -> Result<String, StoreError> {
        Self::text(tag, self.req(tag)?)
    }

    fn opt_str(&mut self, tag: u8) -> Result<Option<String>, StoreError> {
        self.opt(tag).map(|b| Self::text(tag, b)).transpose()
    }

    fn uuid(&mut self, tag: u8) -> Result<uuid::Uuid, StoreError> {
        Ok(uuid::Uuid::from_bytes(Self::fixed(tag, self.req(tag)?)?))
    }

    fn opt_uuid(&mut self, tag: u8) -> Result<Option<uuid::Uuid>, StoreError> {
        self.opt(tag)
            .map(|b| Ok(uuid::Uuid::from_bytes(Self::fixed(tag, b)?)))
            .transpose()
    }

    fn map(&mut self, tag: u8) -> Result<BTreeMap<String, String>, StoreError> {
        let mut m = BTreeMap::new();
        while let Some(k) = self.opt(tag) {
            let k = Self::text(tag, k)?;
            let v = self.str(tag)?;
            if m.last_key_value().is_some_and(|(last, _)| *last >= k) {
                return Err(corrupt(&format!("map field {tag} out of key order")));
            }
            m.insert(k, v);
        }
        Ok(m)
    }

    fn strings(&mut self, tag: u8) -> Result<Vec<String>, StoreError> {
        let mut v: Vec<String> = Vec::new();
        while let Some(b) = self.opt(tag) {
            let s = Self::text(tag, b)?;
            if v.last().is_some_and(|last| *last >= s) {
                return Err(corrupt(&format!("list field {tag} out of order")));
            }
            v.push(s);
        }
        Ok(v)
    }
}

fn name<T>(tag: u8, r: Result<T, crate::SilsilaError>) -> Result<T, StoreError> {
    r.map_err(|_| corrupt(&format!("field {tag} is not a valid name")))
}

impl Record for NamespaceRecord {
    const TYPE: u8 = 1;

    fn write_fields(&self, w: &mut Writer) {
        w.uuid(1, self.id.0);
        w.str(2, self.name.as_str());
        w.i64(3, self.created_at_ms.0);
        w.map(4, &self.attributes);
    }

    fn read_fields(r: &mut Reader<'_>) -> Result<Self, StoreError> {
        Ok(Self {
            id: NamespaceId(r.uuid(1)?),
            name: name(2, NamespaceName::new(r.str(2)?))?,
            created_at_ms: EpochMs(r.i64(3)?),
            attributes: r.map(4)?,
        })
    }
}

impl Record for RevisionInfo {
    const TYPE: u8 = 2;

    fn write_fields(&self, w: &mut Writer) {
        w.u64(1, self.rev.0);
        w.i64(2, self.committed_at_ms.0);
        match &self.kind {
            RevisionKind::Write => w.u8(3, 0),
            RevisionKind::Redaction { ticket_id, reason } => {
                w.u8(3, 1);
                w.str(4, ticket_id);
                w.str(5, reason);
            }
        }
        w.str(6, &self.source_id);
        if let Some(k) = &self.idempotency_key {
            w.str(7, k);
        }
        w.map(8, &self.attributes);
    }

    fn read_fields(r: &mut Reader<'_>) -> Result<Self, StoreError> {
        let rev = Rev(r.u64(1)?);
        let committed_at_ms = EpochMs(r.i64(2)?);
        let kind = match r.u8(3)? {
            0 => RevisionKind::Write,
            1 => RevisionKind::Redaction {
                ticket_id: r.str(4)?,
                reason: r.str(5)?,
            },
            _ => return Err(corrupt("field 3 is not a revision kind")),
        };
        Ok(Self {
            rev,
            committed_at_ms,
            kind,
            source_id: r.str(6)?,
            idempotency_key: r.opt_str(7)?,
            attributes: r.map(8)?,
        })
    }
}

impl Record for PredicateDef {
    const TYPE: u8 = 3;

    fn write_fields(&self, w: &mut Writer) {
        w.str(1, self.name.as_str());
        w.u8(
            2,
            match self.cardinality {
                Cardinality::Functional => 0,
                Cardinality::Multi => 1,
            },
        );
        let (t, kind) = match &self.value_type {
            ValueType::Node { kind } => (0, kind.as_ref()),
            ValueType::Bool => (1, None),
            ValueType::Int => (2, None),
            ValueType::Float => (3, None),
            ValueType::Text => (4, None),
            ValueType::Time => (5, None),
        };
        w.u8(3, t);
        if let Some(k) = kind {
            w.str(4, k.as_str());
        }
        w.str(5, &self.description);
        w.u64(6, self.defined_rev.0);
    }

    fn read_fields(r: &mut Reader<'_>) -> Result<Self, StoreError> {
        let pname = name(1, PredicateName::new(r.str(1)?))?;
        let cardinality = match r.u8(2)? {
            0 => Cardinality::Functional,
            1 => Cardinality::Multi,
            _ => return Err(corrupt("field 2 is not a cardinality")),
        };
        let t = r.u8(3)?;
        let kind = r
            .opt_str(4)?
            .map(|k| name(4, NodeKind::new(k)))
            .transpose()?;
        let value_type = match (t, kind) {
            (0, kind) => ValueType::Node { kind },
            (1, None) => ValueType::Bool,
            (2, None) => ValueType::Int,
            (3, None) => ValueType::Float,
            (4, None) => ValueType::Text,
            (5, None) => ValueType::Time,
            _ => return Err(corrupt("field 3 is not a value type")),
        };
        Ok(Self {
            name: pname,
            cardinality,
            value_type,
            description: r.str(5)?,
            defined_rev: Rev(r.u64(6)?),
        })
    }
}

impl Record for NodeRecord {
    const TYPE: u8 = 4;

    fn write_fields(&self, w: &mut Writer) {
        w.uuid(1, self.id.0);
        w.str(2, self.kind.as_str());
        w.str(3, self.key.as_str());
        w.u64(4, self.created_rev.0);
        if let Some(r) = self.redacted_rev {
            w.u64(5, r.0);
        }
    }

    fn read_fields(r: &mut Reader<'_>) -> Result<Self, StoreError> {
        Ok(Self {
            id: NodeId(r.uuid(1)?),
            kind: name(2, NodeKind::new(r.str(2)?))?,
            key: name(3, NodeKey::new(r.str(3)?))?,
            created_rev: Rev(r.u64(4)?),
            redacted_rev: r.opt_u64(5)?.map(Rev),
        })
    }
}

fn cause_code(c: VersionCause) -> u8 {
    match c {
        VersionCause::Asserted => 0,
        VersionCause::Corrected => 1,
        VersionCause::Reaffirmed => 2,
        VersionCause::Merged => 3,
        VersionCause::Trimmed => 4,
        VersionCause::Ended => 5,
    }
}

impl Record for FactVersionBody {
    const TYPE: u8 = 5;

    fn write_fields(&self, w: &mut Writer) {
        w.uuid(1, self.id.0);
        w.uuid(2, self.subject.0);
        w.str(3, self.predicate.as_str());
        match &self.object {
            FactObject::Node(n) => {
                w.u8(4, 0);
                w.uuid(5, n.0);
            }
            FactObject::Literal(Literal::Bool(b)) => {
                w.u8(4, 1);
                w.u8(5, u8::from(*b));
            }
            FactObject::Literal(Literal::Int(i)) => {
                w.u8(4, 2);
                w.i64(5, *i);
            }
            FactObject::Literal(Literal::Float(f)) => {
                w.u8(4, 3);
                w.u64(5, f.get().to_bits());
            }
            FactObject::Literal(Literal::Text(t)) => {
                w.u8(4, 4);
                w.str(5, t);
            }
            FactObject::Literal(Literal::Time(t)) => {
                w.u8(4, 5);
                w.i64(5, t.0);
            }
        }
        w.i64(6, self.valid.from.0);
        if let Some(to) = self.valid.to {
            w.i64(7, to.0);
        }
        w.u64(8, self.tx_from.0);
        w.u32(9, self.confidence.get().to_bits());
        w.u32(10, self.evidence_count);
        w.i64(11, self.evidence_at_ms.0);
        w.u8(12, cause_code(self.cause));
        if let Some(p) = self.prior {
            w.uuid(13, p.0);
        }
        w.str(14, &self.provenance.source_id);
        w.map(15, &self.provenance.attributes);
        if let Some(m) = &self.redaction {
            w.u64(16, m.rev.0);
            w.u8(17, u8::from(m.object));
            w.u8(18, u8::from(m.source_id));
            for k in &m.attribute_keys {
                w.str(19, k);
            }
        }
    }

    fn read_fields(r: &mut Reader<'_>) -> Result<Self, StoreError> {
        let id = FactVersionId(r.uuid(1)?);
        let subject = NodeId(r.uuid(2)?);
        let predicate = name(3, PredicateName::new(r.str(3)?))?;
        let object = match r.u8(4)? {
            0 => FactObject::Node(NodeId(r.uuid(5)?)),
            1 => FactObject::Literal(Literal::Bool(r.bool(5)?)),
            2 => FactObject::Literal(Literal::Int(r.i64(5)?)),
            3 => {
                let bits = r.u64(5)?;
                // F64 normalises -0.0, so its bits would not re-encode to the stored ones.
                if bits == (-0.0f64).to_bits() {
                    return Err(corrupt("field 5 is a negative zero"));
                }
                let f = F64::new(f64::from_bits(bits))
                    .map_err(|_| corrupt("field 5 is not a finite float"))?;
                FactObject::Literal(Literal::Float(f))
            }
            4 => FactObject::Literal(Literal::Text(r.str(5)?)),
            5 => FactObject::Literal(Literal::Time(EpochMs(r.i64(5)?))),
            _ => return Err(corrupt("field 4 is not an object kind")),
        };
        let valid = Interval::new(EpochMs(r.i64(6)?), r.opt_i64(7)?.map(EpochMs))
            .map_err(|_| corrupt("fields 6-7 are an empty interval"))?;
        let tx_from = Rev(r.u64(8)?);
        let bits = r.u32(9)?;
        // Confidence normalises -0.0 too, so a stored negative zero would not re-encode to the same bytes.
        if bits == (-0.0f32).to_bits() {
            return Err(corrupt("field 9 is a negative zero"));
        }
        let confidence = Confidence::new(f32::from_bits(bits))
            .map_err(|_| corrupt("field 9 is not a confidence"))?;
        let evidence_count = r.u32(10)?;
        let evidence_at_ms = EpochMs(r.i64(11)?);
        let cause = match r.u8(12)? {
            0 => VersionCause::Asserted,
            1 => VersionCause::Corrected,
            2 => VersionCause::Reaffirmed,
            3 => VersionCause::Merged,
            4 => VersionCause::Trimmed,
            5 => VersionCause::Ended,
            _ => return Err(corrupt("field 12 is not a cause")),
        };
        let prior = r.opt_uuid(13)?.map(FactVersionId);
        let provenance = Provenance {
            source_id: r.str(14)?,
            attributes: r.map(15)?,
        };
        let redaction = match r.opt_u64(16)? {
            None => None,
            Some(rev) => Some(RedactionMark {
                rev: Rev(rev),
                object: r.bool(17)?,
                source_id: r.bool(18)?,
                attribute_keys: r.strings(19)?,
            }),
        };
        Ok(Self {
            id,
            subject,
            predicate,
            object,
            valid,
            tx_from,
            confidence,
            evidence_count,
            evidence_at_ms,
            cause,
            prior,
            provenance,
            redaction,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn uuid_s() -> impl Strategy<Value = uuid::Uuid> {
        any::<u128>().prop_map(uuid::Uuid::from_u128)
    }

    fn map_s() -> impl Strategy<Value = BTreeMap<String, String>> {
        proptest::collection::btree_map("[a-z✓]{1,6}", "\\PC{0,8}", 0..4)
    }

    fn ns_s() -> impl Strategy<Value = NamespaceRecord> {
        (
            uuid_s(),
            "[a-z0-9][a-z0-9_.:-]{0,20}",
            any::<i64>(),
            map_s(),
        )
            .prop_map(|(id, name, t, attributes)| NamespaceRecord {
                id: NamespaceId(id),
                name: NamespaceName::new(name).unwrap(),
                created_at_ms: EpochMs(t),
                attributes,
            })
    }

    fn rev_s() -> impl Strategy<Value = RevisionInfo> {
        let kind = prop_oneof![
            Just(RevisionKind::Write),
            ("[A-Za-z0-9_.:-]{1,12}", "\\PC{1,12}")
                .prop_map(|(ticket_id, reason)| RevisionKind::Redaction { ticket_id, reason }),
        ];
        (
            any::<u64>(),
            any::<i64>(),
            kind,
            "\\PC{1,10}",
            proptest::option::of("\\PC{1,10}"),
            map_s(),
        )
            .prop_map(|(rev, t, kind, source_id, idempotency_key, attributes)| {
                RevisionInfo {
                    rev: Rev(rev),
                    committed_at_ms: EpochMs(t),
                    kind,
                    source_id,
                    idempotency_key,
                    attributes,
                }
            })
    }

    fn value_type_s() -> impl Strategy<Value = ValueType> {
        prop_oneof![
            proptest::option::of("[A-Za-z][A-Za-z0-9_.:-]{0,8}").prop_map(|k| ValueType::Node {
                kind: k.map(|k| NodeKind::new(k).unwrap())
            }),
            Just(ValueType::Bool),
            Just(ValueType::Int),
            Just(ValueType::Float),
            Just(ValueType::Text),
            Just(ValueType::Time),
        ]
    }

    fn pred_s() -> impl Strategy<Value = PredicateDef> {
        (
            "[a-z][a-z0-9_.:-]{0,20}",
            any::<bool>(),
            value_type_s(),
            "\\PC{0,20}",
            any::<u64>(),
        )
            .prop_map(|(n, f, value_type, description, r)| PredicateDef {
                name: PredicateName::new(n).unwrap(),
                cardinality: if f {
                    Cardinality::Functional
                } else {
                    Cardinality::Multi
                },
                value_type,
                description,
                defined_rev: Rev(r),
            })
    }

    fn node_s() -> impl Strategy<Value = NodeRecord> {
        (
            uuid_s(),
            "[A-Za-z][A-Za-z0-9_.:-]{0,8}",
            "[^\\p{Cc}]{1,16}",
            any::<u64>(),
            proptest::option::of(any::<u64>()),
        )
            .prop_map(|(id, kind, key, c, red)| NodeRecord {
                id: NodeId(id),
                kind: NodeKind::new(kind).unwrap(),
                key: NodeKey::new(key).unwrap(),
                created_rev: Rev(c),
                redacted_rev: red.map(Rev),
            })
    }

    fn object_s() -> impl Strategy<Value = FactObject> {
        prop_oneof![
            uuid_s().prop_map(|u| FactObject::Node(NodeId(u))),
            any::<bool>().prop_map(|b| FactObject::Literal(Literal::Bool(b))),
            any::<i64>().prop_map(|i| FactObject::Literal(Literal::Int(i))),
            any::<f64>()
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(|f| FactObject::Literal(Literal::Float(F64::new(f).unwrap()))),
            "\\PC{0,20}".prop_map(|t| FactObject::Literal(Literal::Text(t))),
            any::<i64>().prop_map(|t| FactObject::Literal(Literal::Time(EpochMs(t)))),
        ]
    }

    fn body_s() -> impl Strategy<Value = FactVersionBody> {
        let interval =
            (any::<i64>(), proptest::option::of(1i64..1_000_000)).prop_map(|(from, len)| {
                let from = from.min(i64::MAX - 1_000_000);
                Interval::new(EpochMs(from), len.map(|l| EpochMs(from + l))).unwrap()
            });
        let mark = proptest::option::of(
            (
                any::<u64>(),
                any::<bool>(),
                any::<bool>(),
                proptest::collection::btree_set("[a-z]{1,4}", 0..3),
            )
                .prop_map(|(rev, object, source_id, keys)| RedactionMark {
                    rev: Rev(rev),
                    object,
                    source_id,
                    attribute_keys: keys.into_iter().collect(),
                }),
        );
        (
            (
                uuid_s(),
                uuid_s(),
                "[a-z][a-z0-9_]{0,8}",
                object_s(),
                interval,
            ),
            (
                any::<u64>(),
                0u32..=1000,
                1u32..u32::MAX,
                any::<i64>(),
                0u8..6,
                proptest::option::of(uuid_s()),
            ),
            ("\\PC{1,10}", map_s(), mark),
        )
            .prop_map(
                |(
                    (id, s, p, object, valid),
                    (tx, c, ev, at, cause, prior),
                    (src, attrs, redaction),
                )| {
                    FactVersionBody {
                        id: FactVersionId(id),
                        subject: NodeId(s),
                        predicate: PredicateName::new(p).unwrap(),
                        object,
                        valid,
                        tx_from: Rev(tx),
                        confidence: Confidence::new(c as f32 / 1000.0).unwrap(),
                        evidence_count: ev,
                        evidence_at_ms: EpochMs(at),
                        cause: [
                            VersionCause::Asserted,
                            VersionCause::Corrected,
                            VersionCause::Reaffirmed,
                            VersionCause::Merged,
                            VersionCause::Trimmed,
                            VersionCause::Ended,
                        ][usize::from(cause)],
                        prior: prior.map(FactVersionId),
                        provenance: Provenance {
                            source_id: src,
                            attributes: attrs,
                        },
                        redaction,
                    }
                },
            )
    }

    fn round_trip<R: Record + PartialEq + std::fmt::Debug>(rec: &R) -> Result<(), TestCaseError> {
        let bytes = encode(rec);
        let back: R = decode(&bytes).map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert_eq!(&back, rec);
        // Canonical: re-encoding the decoded value gives the same bytes.
        prop_assert_eq!(encode(&back), bytes);
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

        #[test]
        fn namespace_round_trip(r in ns_s()) { round_trip(&r)?; }

        #[test]
        fn revision_round_trip(r in rev_s()) { round_trip(&r)?; }

        #[test]
        fn predicate_round_trip(r in pred_s()) { round_trip(&r)?; }

        #[test]
        fn node_round_trip(r in node_s()) { round_trip(&r)?; }

        #[test]
        fn body_round_trip(r in body_s()) { round_trip(&r)?; }
    }

    fn sample_body() -> FactVersionBody {
        FactVersionBody {
            id: FactVersionId(uuid::Uuid::from_u128(1)),
            subject: NodeId(uuid::Uuid::from_u128(2)),
            predicate: PredicateName::new("p").unwrap(),
            object: FactObject::Literal(Literal::Text("x".into())),
            valid: Interval::since(EpochMs(0)),
            tx_from: Rev(1),
            confidence: Confidence::ONE,
            evidence_count: 1,
            evidence_at_ms: EpochMs(5),
            cause: VersionCause::Asserted,
            prior: None,
            provenance: Provenance::new("e"),
            redaction: None,
        }
    }

    fn field(tag: u8, bytes: &[u8]) -> Vec<u8> {
        let mut v = vec![tag];
        v.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_be_bytes());
        v.extend_from_slice(bytes);
        v
    }

    fn corrupt_msg(r: Result<FactVersionBody, StoreError>) -> String {
        match r {
            Err(StoreError::Corrupt(m)) => m,
            other => panic!("expected Corrupt, got {other:?}"),
        }
    }

    #[test]
    fn non_canonical_and_damaged_input_is_corrupt() {
        let good = encode(&sample_body());
        assert_eq!(decode::<FactVersionBody>(&good).unwrap(), sample_body());
        // An unknown tag (after the last known one) and a repeated field.
        let mut unknown = good.clone();
        unknown.extend(field(99, b"?"));
        assert!(corrupt_msg(decode(&unknown)).contains("99"));
        let mut repeated = good.clone();
        repeated.extend(field(14, b"e"));
        assert!(decode::<FactVersionBody>(&repeated).is_err());
        // A field out of order.
        let mut swapped = good[..4].to_vec();
        swapped.extend(field(2, &[0; 16]));
        swapped.extend(field(1, &[0; 16]));
        assert!(corrupt_msg(decode(&swapped)).contains("out of order"));
        // Truncation, a bad header, another version or record type.
        assert!(decode::<FactVersionBody>(&good[..good.len() - 1]).is_err());
        assert!(decode::<FactVersionBody>(&good[..good.len() - 3]).is_err());
        assert!(decode::<FactVersionBody>(&good[..3]).is_err());
        let mut magic = good.clone();
        magic[0] = b'X';
        assert!(decode::<FactVersionBody>(&magic).is_err());
        let mut version = good.clone();
        version[2] = 2;
        assert!(matches!(
            decode::<FactVersionBody>(&version),
            Err(StoreError::UnsupportedFormat(2))
        ));
        assert!(decode::<NodeRecord>(&good).is_err());
        // The text is not echoed in errors.
        let secret = FactVersionBody {
            object: FactObject::Literal(Literal::Text("s3cret".into())),
            ..sample_body()
        };
        let mut bad = encode(&secret);
        bad.extend(field(99, b"?"));
        assert!(!corrupt_msg(decode(&bad)).contains("s3cret"));
    }

    /// Builds a body record by hand, replacing field `tag` with `bytes` (or dropping it for `None`).
    fn with_field(tag: u8, bytes: Option<&[u8]>) -> Vec<u8> {
        let good = encode(&sample_body());
        let mut r = Reader::parse(&good[4..]).unwrap();
        let mut out = good[..4].to_vec();
        let mut placed = false;
        for (t, b) in std::mem::take(&mut r.fields) {
            if t == tag {
                placed = true;
                if let Some(x) = bytes {
                    out.extend(field(t, x));
                }
            } else {
                if t > tag && !placed {
                    placed = true;
                    if let Some(x) = bytes {
                        out.extend(field(tag, x));
                    }
                }
                out.extend(field(t, b));
            }
        }
        if !placed && let Some(x) = bytes {
            out.extend(field(tag, x));
        }
        out
    }

    #[test]
    fn invalid_values_are_corrupt() {
        let zero = 0i64.to_be_bytes();
        let two = 2.0f32.to_bits().to_be_bytes();
        let negative_zero = (-0.0f32).to_bits().to_be_bytes();
        let cases: Vec<(u8, Option<&[u8]>)> = vec![
            (1, None),                 // missing id
            (1, Some(&[0; 15])),       // wrong width
            (3, Some(b"Bad Name")),    // invalid predicate name
            (3, Some(&[0xff, 0xfe])),  // not UTF-8
            (4, Some(&[9])),           // unknown object kind
            (7, Some(&zero)),          // empty interval [0, 0)
            (9, Some(&two)),           // confidence > 1
            (9, Some(&negative_zero)), // confidence -0.0 (not canonical)
            (12, Some(&[9])),          // unknown cause
        ];
        for (tag, bytes) in cases {
            assert!(
                decode::<FactVersionBody>(&with_field(tag, bytes)).is_err(),
                "field {tag}"
            );
        }
        let positive_zero = 0.0f32.to_bits().to_be_bytes();
        assert!(decode::<FactVersionBody>(&with_field(9, Some(&positive_zero))).is_ok());
        let float = |bits: u64| {
            let mut b = with_field(4, Some(&[3]));
            let r = Reader::parse(&b[4..]).unwrap();
            let fields: Vec<(u8, Vec<u8>)> =
                r.fields.iter().map(|(t, x)| (*t, x.to_vec())).collect();
            b.truncate(4);
            for (t, x) in fields {
                let x = if t == 5 {
                    bits.to_be_bytes().to_vec()
                } else {
                    x
                };
                b.extend(field(t, &x));
            }
            decode::<FactVersionBody>(&b)
        };
        assert!(float(f64::NAN.to_bits()).is_err());
        assert!(float((-0.0f64).to_bits()).is_err());
        assert!(float(1.5f64.to_bits()).is_ok());
        // Bool fields and kinds of the other records.
        let mut mark = sample_body();
        mark.redaction = Some(RedactionMark {
            rev: Rev(2),
            object: true,
            source_id: false,
            attribute_keys: vec!["b".into(), "a".into()],
        });
        assert!(
            decode::<FactVersionBody>(&encode(&mark)).is_err(),
            "keys out of order"
        );
        let mut rev = encode(&RevisionInfo {
            rev: Rev(1),
            committed_at_ms: EpochMs(0),
            kind: RevisionKind::Write,
            source_id: "s".into(),
            idempotency_key: None,
            attributes: BTreeMap::from([("b".into(), "1".into())]),
        });
        assert!(decode::<RevisionInfo>(&rev).is_ok());
        rev.extend(field(8, b"a"));
        rev.extend(field(8, b"2"));
        assert!(
            decode::<RevisionInfo>(&rev).is_err(),
            "map keys out of order"
        );
        let mut pred = encode(&PredicateDef {
            name: PredicateName::new("p").unwrap(),
            cardinality: Cardinality::Multi,
            value_type: ValueType::Int,
            description: String::new(),
            defined_rev: Rev(1),
        });
        assert!(decode::<PredicateDef>(&pred).is_ok());
        pred[4 + 5 + 1 + 5] = 7; // cardinality byte
        assert!(decode::<PredicateDef>(&pred).is_err());
    }

    /// `bytes` with the first field of `tag` replaced by `value`, or `value` inserted in tag order.
    fn replace_field(bytes: &[u8], tag: u8, value: &[u8]) -> Vec<u8> {
        let r = Reader::parse(&bytes[4..]).unwrap();
        let mut out = bytes[..4].to_vec();
        let mut done = false;
        for (t, b) in &r.fields {
            if !done && *t >= tag {
                out.extend(field(tag, value));
                done = true;
                if *t == tag {
                    continue;
                }
            }
            out.extend(field(*t, b));
        }
        if !done {
            out.extend(field(tag, value));
        }
        out
    }

    #[test]
    fn invalid_enums_and_bools_are_corrupt() {
        let rev = encode(&RevisionInfo {
            rev: Rev(1),
            committed_at_ms: EpochMs(0),
            kind: RevisionKind::Write,
            source_id: "s".into(),
            idempotency_key: Some("k".into()),
            attributes: BTreeMap::new(),
        });
        assert!(decode::<RevisionInfo>(&replace_field(&rev, 3, &[3])).is_err());
        let pred = encode(&PredicateDef {
            name: PredicateName::new("p").unwrap(),
            cardinality: Cardinality::Functional,
            value_type: ValueType::Int,
            description: "d".into(),
            defined_rev: Rev(1),
        });
        assert!(decode::<PredicateDef>(&pred).is_ok());
        assert!(decode::<PredicateDef>(&replace_field(&pred, 3, &[9])).is_err());
        assert!(
            decode::<PredicateDef>(&replace_field(&pred, 4, b"Kind")).is_err(),
            "a node kind on an Int predicate"
        );
        assert!(decode::<PredicateDef>(&replace_field(&pred, 4, b"bad kind")).is_err());
        let node = encode(&NodeRecord {
            id: NodeId(uuid::Uuid::from_u128(1)),
            kind: NodeKind::new("K").unwrap(),
            key: NodeKey::new("k").unwrap(),
            created_rev: Rev(1),
            redacted_rev: Some(Rev(2)),
        });
        assert!(decode::<NodeRecord>(&replace_field(&node, 5, &[0; 7])).is_err());
        let mut marked = sample_body();
        marked.redaction = Some(RedactionMark {
            rev: Rev(2),
            object: true,
            source_id: false,
            attribute_keys: vec![],
        });
        let b = encode(&marked);
        assert_eq!(decode::<FactVersionBody>(&b).unwrap(), marked);
        assert!(decode::<FactVersionBody>(&replace_field(&b, 17, &[2])).is_err());
        assert!(decode::<FactVersionBody>(&replace_field(&b, 13, &[0; 3])).is_err());
        assert!(decode::<FactVersionBody>(&replace_field(&b, 7, &[0; 3])).is_err());
        let ns = encode(&NamespaceRecord {
            id: NamespaceId(uuid::Uuid::from_u128(1)),
            name: NamespaceName::new("ns").unwrap(),
            created_at_ms: EpochMs(0),
            attributes: BTreeMap::from([("k".into(), "v".into())]),
        });
        assert!(decode::<NamespaceRecord>(&replace_field(&ns, 2, b"Bad")).is_err());
        // A map key without its value.
        let dangling = &ns[..ns.len() - 6];
        assert!(decode::<NamespaceRecord>(dangling).is_err());
    }
}
