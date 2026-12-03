//! Data model (spec 03 §3): time and revision numbers, ids, validated names, intervals, literals, predicates, nodes,
//! fact versions, revisions and namespaces.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::error::{OpError, SilsilaError};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Milliseconds since the Unix epoch. Valid time and timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize), serde(transparent))]
pub struct EpochMs(pub i64);

/// Commit-ordered revision number within one namespace. 0 = empty namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize), serde(transparent))]
pub struct Rev(pub u64);

impl Rev {
    /// The revision after this one.
    #[must_use]
    pub fn next(self) -> Rev {
        Rev(self.0.saturating_add(1))
    }
}

macro_rules! uuid_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        #[cfg_attr(feature = "serde", derive(Serialize, Deserialize), serde(transparent))]
        pub struct $name(pub uuid::Uuid);

        // Two words instead of a length-prefixed byte slice: cheaper for the arena's id maps.
        impl Hash for $name {
            fn hash<H: Hasher>(&self, state: &mut H) {
                let (hi, lo) = self.0.as_u64_pair();
                state.write_u64(hi);
                state.write_u64(lo);
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }
    };
}

uuid_id!(
    /// Engine-generated id of a namespace (`Graph::create_namespace`); a host never supplies one.
    NamespaceId
);
uuid_id!(
    /// Id of a node.
    NodeId
);
uuid_id!(
    /// Id of one fact version.
    FactVersionId
);

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
}

fn valid_namespace_name(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|&c| is_name_byte(c))
}

fn valid_predicate_name(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|&c| is_name_byte(c))
}

fn valid_node_kind(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_alphabetic()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-'))
}

/// 1..=`max` bytes of UTF-8 without control characters.
pub(crate) fn valid_label(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len()) && !s.chars().any(char::is_control)
}

macro_rules! validated_name {
    ($(#[$doc:meta])* $name:ident, $check:expr, $field:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[cfg_attr(feature = "serde", derive(Serialize, Deserialize), serde(try_from = "String", into = "String"))]
        pub struct $name(String);

        impl $name {
            /// Validates `s`.
            ///
            /// # Errors
            ///
            #[doc = concat!("`SilsilaError::InvalidName { field: \"", $field, "\" }` when `s` does not match the rule.")]
            pub fn new(s: impl Into<String>) -> Result<Self, SilsilaError> {
                let s = s.into();
                let check: fn(&str) -> bool = $check;
                if check(&s) {
                    Ok(Self(s))
                } else {
                    Err(SilsilaError::InvalidName { field: $field })
                }
            }

            /// The name as a string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = SilsilaError;
            fn try_from(s: String) -> Result<Self, SilsilaError> {
                Self::new(s)
            }
        }

        impl From<$name> for String {
            fn from(n: $name) -> String {
                n.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

validated_name!(
    /// Namespace name: `^[a-z0-9][a-z0-9_.:-]{0,127}$` (`/` is not allowed; hosts use `.` or `:`).
    NamespaceName,
    valid_namespace_name,
    "namespace"
);
validated_name!(
    /// Predicate name: `^[a-z][a-z0-9_.:-]{0,127}$`.
    PredicateName,
    valid_predicate_name,
    "predicate"
);
validated_name!(
    /// Node kind: `^[A-Za-z][A-Za-z0-9_.:-]{0,63}$`.
    NodeKind,
    valid_node_kind,
    "kind"
);
validated_name!(
    /// Node key: 1..=512 bytes of UTF-8 without control characters. The host normalises it (case, whitespace).
    NodeKey,
    |s| valid_label(s, 512),
    "key"
);

impl fmt::Display for NamespaceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for PredicateName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for NodeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `a < b` for interval ends, where `None` is +infinity.
fn end_lt(a: Option<EpochMs>, b: Option<EpochMs>) -> bool {
    match (a, b) {
        (_, None) => a.is_some(),
        (None, Some(_)) => false,
        (Some(x), Some(y)) => x < y,
    }
}

/// Valid-time interval `[from, to)`. `to = None` means +infinity. Never empty when built by [`Interval::new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Interval {
    /// Inclusive start.
    pub from: EpochMs,
    /// Exclusive end; `None` = +infinity.
    pub to: Option<EpochMs>,
}

impl Interval {
    /// `[from, to)`.
    ///
    /// # Errors
    ///
    /// `SilsilaError::InvalidInterval` unless `to > from`.
    pub fn new(from: EpochMs, to: Option<EpochMs>) -> Result<Self, SilsilaError> {
        let i = Self { from, to };
        if i.is_valid() {
            Ok(i)
        } else {
            Err(SilsilaError::InvalidInterval)
        }
    }

    /// `[from, +inf)`.
    #[must_use]
    pub fn since(from: EpochMs) -> Self {
        Self { from, to: None }
    }

    /// True when the interval is not empty (`to > from`).
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.to.is_none_or(|t| t > self.from)
    }

    /// `from <= t < to`.
    #[must_use]
    pub fn contains(&self, t: EpochMs) -> bool {
        self.from <= t && self.to.is_none_or(|u| t < u)
    }

    /// Non-empty intersection.
    #[must_use]
    pub fn overlaps(&self, o: &Interval) -> bool {
        end_lt(Some(o.from), self.to) && end_lt(Some(self.from), o.to)
    }

    /// Overlapping or adjacent (`self.to == o.from` or `o.to == self.from`).
    #[must_use]
    pub fn touches(&self, o: &Interval) -> bool {
        self.overlaps(o) || self.to == Some(o.from) || o.to == Some(self.from)
    }

    /// `o` lies inside `self`.
    #[must_use]
    pub fn contains_interval(&self, o: &Interval) -> bool {
        self.from <= o.from && !end_lt(self.to, o.to)
    }

    /// Smallest interval covering both.
    #[must_use]
    pub fn hull(&self, o: &Interval) -> Interval {
        Interval {
            from: self.from.min(o.from),
            to: if end_lt(self.to, o.to) { o.to } else { self.to },
        }
    }

    /// Parts of `self` outside `cut`: (left = `[self.from, cut.from)` part, right = `[cut.to, self.to)` part), each
    /// `None` when empty.
    #[must_use]
    pub fn minus(&self, cut: &Interval) -> (Option<Interval>, Option<Interval>) {
        let left = (self.from < cut.from).then(|| Interval {
            from: self.from,
            to: if end_lt(self.to, Some(cut.from)) {
                self.to
            } else {
                Some(cut.from)
            },
        });
        let right = cut.to.and_then(|ct| {
            end_lt(Some(ct), self.to).then(|| Interval {
                from: self.from.max(ct),
                to: self.to,
            })
        });
        (left, right)
    }
}

/// A finite `f64`. `-0.0` is normalised to `0.0`; `Eq`, `Ord` and `Hash` use the bit pattern via `total_cmp`.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(
    feature = "serde",
    derive(Serialize, Deserialize),
    serde(try_from = "f64", into = "f64")
)]
pub struct F64(f64);

impl F64 {
    /// Validates `v`.
    ///
    /// # Errors
    ///
    /// `OpError::InvalidLiteral` for NaN and ±infinity.
    pub fn new(v: f64) -> Result<Self, OpError> {
        if v.is_finite() {
            // Adding +0.0 turns -0.0 into +0.0 and leaves every other finite value unchanged.
            Ok(Self(v + 0.0))
        } else {
            Err(OpError::InvalidLiteral)
        }
    }

    /// The value.
    #[must_use]
    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for F64 {
    type Error = OpError;
    fn try_from(v: f64) -> Result<Self, OpError> {
        Self::new(v)
    }
}

impl From<F64> for f64 {
    fn from(v: F64) -> f64 {
        v.0
    }
}

impl PartialEq for F64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0) == Ordering::Equal
    }
}

impl Eq for F64 {}

impl PartialOrd for F64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for F64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl Hash for F64 {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

/// A typed literal object.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Literal {
    /// Boolean.
    Bool(bool),
    /// 64-bit integer.
    Int(i64),
    /// Finite float.
    Float(F64),
    /// UTF-8 text, at most 16,384 bytes (spec 03 §3 limits).
    Text(String),
    /// A point in time.
    Time(EpochMs),
}

impl Literal {
    /// The placeholder a redaction writes for this literal's type (spec 03 §4.8).
    pub(crate) fn placeholder(&self, marker: &str) -> Literal {
        match self {
            Literal::Bool(_) => Literal::Bool(false),
            Literal::Int(_) => Literal::Int(0),
            Literal::Float(_) => Literal::Float(F64(0.0)),
            Literal::Text(_) => Literal::Text(marker.to_owned()),
            Literal::Time(_) => Literal::Time(EpochMs(0)),
        }
    }

    pub(crate) fn same_kind(&self, other: &Literal) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// The object of a fact: a node or a typed literal. `Ord`: `Node < Literal`, then by value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum FactObject {
    /// An edge to a node.
    Node(NodeId),
    /// A literal value.
    Literal(Literal),
}

impl FactObject {
    /// The object node, if any.
    #[must_use]
    pub fn as_node(&self) -> Option<NodeId> {
        match self {
            FactObject::Node(n) => Some(*n),
            FactObject::Literal(_) => None,
        }
    }
}

/// How many values a predicate holds at one valid instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Cardinality {
    /// At most one value at every valid instant (SIL-4).
    Functional,
    /// Any number of distinct values.
    Multi,
}

/// The value type of a predicate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ValueType {
    /// A node object, optionally of one kind.
    Node {
        /// Required kind of the object node.
        kind: Option<NodeKind>,
    },
    /// `Literal::Bool`.
    Bool,
    /// `Literal::Int`.
    Int,
    /// `Literal::Float`.
    Float,
    /// `Literal::Text`.
    Text,
    /// `Literal::Time`.
    Time,
}

impl ValueType {
    /// True when a literal has exactly this type (`Int` does not accept `Float`).
    #[must_use]
    pub fn accepts_literal(&self, l: &Literal) -> bool {
        matches!(
            (self, l),
            (ValueType::Bool, Literal::Bool(_))
                | (ValueType::Int, Literal::Int(_))
                | (ValueType::Float, Literal::Float(_))
                | (ValueType::Text, Literal::Text(_))
                | (ValueType::Time, Literal::Time(_))
        )
    }
}

/// A predicate registered in a namespace. Immutable once defined (D-03-3).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct PredicateDef {
    /// Name, unique per namespace.
    pub name: PredicateName,
    /// Cardinality.
    pub cardinality: Cardinality,
    /// Value type.
    pub value_type: ValueType,
    /// Informational, at most 1,024 bytes.
    pub description: String,
    /// The revision that defined it (set by the engine).
    pub defined_rev: Rev,
}

/// A node: immutable identity (kind + key). Mutable properties are facts with literal objects (D-03-2).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct NodeRecord {
    /// Id.
    pub id: NodeId,
    /// Kind.
    pub kind: NodeKind,
    /// Key, unique per `(namespace, kind)`; after a node redaction `"<marker>:<node id>"` (§4.8).
    pub key: NodeKey,
    /// Revision that created the node.
    pub created_rev: Rev,
    /// `Some(k)`: the key was replaced by redaction revision `k`.
    pub redacted_rev: Option<Rev>,
}

/// Generic provenance; silsila never interprets attributes. Limits are checked on every write.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Provenance {
    /// 1..=256 bytes, e.g. a host event id.
    pub source_id: String,
    /// At most 32 entries; key 1..=64 bytes, value at most 1,024 bytes.
    pub attributes: BTreeMap<String, String>,
}

impl Provenance {
    /// Provenance with a source id and no attributes.
    #[must_use]
    pub fn new(source_id: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            attributes: BTreeMap::new(),
        }
    }

    /// Checks the limits of spec 03 §3.
    ///
    /// # Errors
    ///
    /// `OpError::TooLarge { field: "provenance" }`.
    pub fn validate(&self) -> Result<(), OpError> {
        use crate::limits::{
            MAX_PROVENANCE_ATTRIBUTES, MAX_PROVENANCE_KEY_BYTES, MAX_PROVENANCE_VALUE_BYTES,
            MAX_SOURCE_ID_BYTES,
        };
        let ok = (1..=MAX_SOURCE_ID_BYTES).contains(&self.source_id.len())
            && self.attributes.len() <= MAX_PROVENANCE_ATTRIBUTES
            && self.attributes.iter().all(|(k, v)| {
                (1..=MAX_PROVENANCE_KEY_BYTES).contains(&k.len())
                    && v.len() <= MAX_PROVENANCE_VALUE_BYTES
            });
        if ok {
            Ok(())
        } else {
            Err(OpError::TooLarge {
                field: "provenance",
            })
        }
    }
}

/// Which content of a fact version a redaction replaced. Present only on redacted versions.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct RedactionMark {
    /// The `Redaction` revision that replaced the content.
    pub rev: Rev,
    /// The literal object was replaced by its placeholder.
    pub object: bool,
    /// `provenance.source_id` was replaced by the marker.
    pub source_id: bool,
    /// Sorted provenance attribute keys whose values were replaced.
    pub attribute_keys: Vec<String>,
}

/// Confidence in `[0, 1]`, finite. Default 1.0.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(Serialize, Deserialize),
    serde(try_from = "f32", into = "f32")
)]
pub struct Confidence(f32);

impl Confidence {
    /// Full confidence.
    pub const ONE: Confidence = Confidence(1.0);

    /// Validates `v`.
    ///
    /// # Errors
    ///
    /// `OpError::InvalidConfidence` unless `0 <= v <= 1`.
    pub fn new(v: f32) -> Result<Self, OpError> {
        if (0.0..=1.0).contains(&v) {
            Ok(Self(v + 0.0))
        } else {
            Err(OpError::InvalidConfidence)
        }
    }

    /// The value.
    #[must_use]
    pub fn get(self) -> f32 {
        self.0
    }
}

impl Default for Confidence {
    fn default() -> Self {
        Self::ONE
    }
}

impl TryFrom<f32> for Confidence {
    type Error = OpError;
    fn try_from(v: f32) -> Result<Self, OpError> {
        Self::new(v)
    }
}

impl From<Confidence> for f32 {
    fn from(c: Confidence) -> f32 {
        c.0
    }
}

/// Why a fact version was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum VersionCause {
    /// New value from `Assert`.
    Asserted,
    /// New value from `Correct`.
    Corrected,
    /// Same object + interval, new evidence or confidence.
    Reaffirmed,
    /// Same object, union of touching/overlapping versions plus the new assertion.
    Merged,
    /// Remainder of a version cut by `Assert` / `Correct`.
    Trimmed,
    /// Remainder of a version cut by `End`.
    Ended,
}

/// Immutable part of a fact version.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct FactVersionBody {
    /// Id.
    pub id: FactVersionId,
    /// Subject node.
    pub subject: NodeId,
    /// Predicate.
    pub predicate: PredicateName,
    /// Object.
    pub object: FactObject,
    /// Valid interval.
    pub valid: Interval,
    /// Revision that inserted the version.
    pub tx_from: Rev,
    /// Confidence.
    pub confidence: Confidence,
    /// Assertions folded into this version, at least 1.
    pub evidence_count: u32,
    /// `committed_at` of the revision that last supplied evidence; inherited by remainders.
    pub evidence_at_ms: EpochMs,
    /// Why it was written.
    pub cause: VersionCause,
    /// The version this one was derived from (`Trimmed` / `Ended` / `Reaffirmed` / `Merged`).
    pub prior: Option<FactVersionId>,
    /// Provenance.
    pub provenance: Provenance,
    /// `None` unless redacted (§4.8); copied into `Trimmed` / `Ended` remainders.
    pub redaction: Option<RedactionMark>,
}

impl FactVersionBody {
    /// True when the literal object was replaced by a redaction.
    #[must_use]
    pub fn object_redacted(&self) -> bool {
        self.redaction.as_ref().is_some_and(|m| m.object)
    }

    /// `same_object` of spec 03 §4.3: equal object and the object is not redacted.
    #[must_use]
    pub fn same_object(&self, o: &FactObject) -> bool {
        self.object == *o && !self.object_redacted()
    }
}

/// Shared body plus the close field. View-scoped reads return it with `tx_to` projected to `None` (SIL-6).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct FactVersion {
    /// The immutable body (swapped only by a redaction).
    pub body: Arc<FactVersionBody>,
    /// The closing revision; `None` while current (or always, in view-scoped reads).
    pub tx_to: Option<Rev>,
}

/// The kind of a revision.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum RevisionKind {
    /// Produced by `Space::write` (§4).
    Write,
    /// Produced by `Space::redact` (§4.8).
    Redaction {
        /// The host ticket id.
        ticket_id: String,
        /// The host's reason.
        reason: String,
    },
}

/// One committed revision.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct RevisionInfo {
    /// Revision number.
    pub rev: Rev,
    /// Commit time, non-decreasing in revision order (SIL-2).
    pub committed_at_ms: EpochMs,
    /// Write or redaction.
    pub kind: RevisionKind,
    /// Who or what wrote it.
    pub source_id: String,
    /// Batch-level dedupe key, at most 256 bytes.
    pub idempotency_key: Option<String>,
    /// Opaque, host-defined.
    pub attributes: BTreeMap<String, String>,
}

/// A namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct NamespaceRecord {
    /// Engine-generated id.
    pub id: NamespaceId,
    /// Host-chosen name.
    pub name: NamespaceName,
    /// Creation time (also the time of revision 0).
    pub created_at_ms: EpochMs,
    /// Immutable, opaque.
    pub attributes: BTreeMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iv(from: i64, to: Option<i64>) -> Interval {
        Interval {
            from: EpochMs(from),
            to: to.map(EpochMs),
        }
    }

    /// Every interval over the small domain 0..6 (finite ends 1..=6 and +inf).
    fn all_intervals() -> Vec<Interval> {
        let mut v = Vec::new();
        for a in 0..6 {
            for b in (a + 1)..=6 {
                v.push(iv(a, Some(b)));
            }
            v.push(iv(a, None));
        }
        v
    }

    /// Cells of an interval inside the domain 0..8 (+inf counts as 8).
    fn cells(i: &Interval) -> Vec<i64> {
        (0..8).filter(|&t| i.contains(EpochMs(t))).collect()
    }

    #[test]
    fn interval_new_rejects_empty_and_since_is_unbounded() {
        assert!(Interval::new(EpochMs(3), Some(EpochMs(3))).is_err());
        assert!(Interval::new(EpochMs(3), Some(EpochMs(2))).is_err());
        assert_eq!(
            Interval::new(EpochMs(3), None).ok(),
            Some(Interval::since(EpochMs(3)))
        );
        assert!(Interval::new(EpochMs(3), Some(EpochMs(4))).is_ok());
    }

    #[test]
    fn interval_operations_match_cell_sets() {
        let all = all_intervals();
        for a in &all {
            for t in 0..8 {
                let expect = a.from.0 <= t && a.to.is_none_or(|u| t < u.0);
                assert_eq!(a.contains(EpochMs(t)), expect);
            }
            for b in &all {
                let (ca, cb) = (cells(a), cells(b));
                let inter = ca.iter().any(|t| cb.contains(t));
                assert_eq!(a.overlaps(b), inter, "{a:?} {b:?}");
                let adjacent = a.to == Some(b.from) || b.to == Some(a.from);
                assert_eq!(a.touches(b), inter || adjacent);
                let contained = cb.iter().all(|t| ca.contains(t))
                    && (a.to.is_none() || b.to.is_some_and(|bt| a.to.is_some_and(|at| bt <= at)));
                assert_eq!(a.contains_interval(b), contained, "{a:?} ⊇ {b:?}");
                let h = a.hull(b);
                assert_eq!(h.from, a.from.min(b.from));
                assert!(h.contains_interval(a) && h.contains_interval(b));
                let (l, r) = a.minus(b);
                let mut rest: Vec<i64> = ca.iter().copied().filter(|t| !cb.contains(t)).collect();
                let mut got: Vec<i64> = l.iter().chain(r.iter()).flat_map(cells).collect();
                rest.sort_unstable();
                got.sort_unstable();
                assert_eq!(got, rest, "{a:?} minus {b:?}");
                for part in l.iter().chain(r.iter()) {
                    assert!(part.is_valid());
                    assert!(a.contains_interval(part));
                    assert!(!part.overlaps(b));
                }
                if let (Some(l), Some(r)) = (l, r) {
                    assert!(l.to.is_some_and(|lt| lt <= r.from));
                }
            }
        }
        // A right part reaching +inf keeps the open end.
        assert_eq!(iv(0, None).minus(&iv(2, Some(4))).1, Some(iv(4, None)));
        assert_eq!(
            iv(0, None).minus(&iv(2, None)),
            (Some(iv(0, Some(2))), None)
        );
    }

    #[test]
    fn f64_rejects_non_finite_and_normalises_negative_zero() {
        assert!(F64::new(f64::NAN).is_err());
        assert!(F64::new(f64::INFINITY).is_err());
        assert!(F64::new(f64::NEG_INFINITY).is_err());
        let z = F64::new(-0.0).unwrap();
        assert_eq!(z.get().to_bits(), 0.0f64.to_bits());
        assert_eq!(z, F64::new(0.0).unwrap());
        let a = F64::new(1.5).unwrap();
        let b = F64::new(-2.0).unwrap();
        assert!(b < a);
        assert_eq!(a.partial_cmp(&b), Some(Ordering::Greater));
        let mut h1 = std::collections::hash_map::DefaultHasher::new();
        let mut h2 = std::collections::hash_map::DefaultHasher::new();
        z.hash(&mut h1);
        F64::new(0.0).unwrap().hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());
        assert_eq!(f64::from(a), 1.5);
        assert!(F64::try_from(f64::NAN).is_err());
    }

    #[test]
    fn confidence_bounds() {
        assert!(Confidence::new(-0.01).is_err());
        assert!(Confidence::new(1.01).is_err());
        assert!(Confidence::new(f32::NAN).is_err());
        assert!(Confidence::new(f32::INFINITY).is_err());
        assert_eq!(Confidence::new(0.0).unwrap().get(), 0.0);
        assert_eq!(
            Confidence::new(-0.0).unwrap().get().to_bits(),
            0.0f32.to_bits()
        );
        assert_eq!(Confidence::new(1.0).unwrap(), Confidence::default());
        assert_eq!(f32::from(Confidence::ONE), 1.0);
        assert!(Confidence::try_from(2.0).is_err());
    }

    #[test]
    fn name_rules_accept_and_reject() {
        let ns_ok = [
            "a",
            "0",
            "daromadar.0b7c.main",
            "a-b_c.d:e",
            &"a".repeat(128),
        ];
        let ns_bad = ["", "A", "-a", "a/b", "a b", "é", &"a".repeat(129), "_a"];
        for s in ns_ok {
            assert!(NamespaceName::new(s).is_ok(), "{s}");
        }
        for s in ns_bad {
            assert!(
                matches!(
                    NamespaceName::new(s),
                    Err(SilsilaError::InvalidName { field: "namespace" })
                ),
                "{s}"
            );
        }
        let p_ok = ["a", "works_at", "x.y:z-1", &"p".repeat(128)];
        let p_bad = ["", "0a", "A", "a b", "a/b", &"p".repeat(129)];
        for s in p_ok {
            assert!(PredicateName::new(s).is_ok(), "{s}");
        }
        for s in p_bad {
            assert!(PredicateName::new(s).is_err(), "{s}");
        }
        let k_ok = ["Person", "a", "Org.Unit:x-1_2", &"K".repeat(64)];
        let k_bad = ["", "1a", "_a", "a b", &"K".repeat(65)];
        for s in k_ok {
            assert!(NodeKind::new(s).is_ok(), "{s}");
        }
        for s in k_bad {
            assert!(NodeKind::new(s).is_err(), "{s}");
        }
        let key_ok = ["x", "Ada Lovelace", "ünïcødé ✓", &"k".repeat(512)];
        let key_bad = ["", "a\nb", "\u{7f}", &"k".repeat(513)];
        for s in key_ok {
            assert!(NodeKey::new(s).is_ok(), "{s}");
        }
        for s in key_bad {
            assert!(
                matches!(
                    NodeKey::new(s),
                    Err(SilsilaError::InvalidName { field: "key" })
                ),
                "{s:?}"
            );
        }
        let n = PredicateName::new("p").unwrap();
        assert_eq!(n.as_str(), "p");
        assert_eq!(n.as_ref(), "p");
        assert_eq!(n.to_string(), "p");
        assert_eq!(String::from(n), "p");
        assert_eq!(
            NamespaceName::try_from("ns".to_owned())
                .unwrap()
                .to_string(),
            "ns"
        );
        assert_eq!(NodeKind::new("K").unwrap().to_string(), "K");
    }

    #[test]
    fn literal_order_kinds_and_value_types() {
        let node = FactObject::Node(NodeId(uuid::Uuid::from_u128(1)));
        let lit = FactObject::Literal(Literal::Bool(false));
        assert!(node < lit);
        assert_eq!(node.as_node(), Some(NodeId(uuid::Uuid::from_u128(1))));
        assert_eq!(lit.as_node(), None);
        let float = Literal::Float(F64::new(1.0).unwrap());
        assert!(ValueType::Float.accepts_literal(&float));
        assert!(!ValueType::Int.accepts_literal(&float));
        assert!(ValueType::Int.accepts_literal(&Literal::Int(1)));
        assert!(ValueType::Bool.accepts_literal(&Literal::Bool(true)));
        assert!(ValueType::Text.accepts_literal(&Literal::Text("x".into())));
        assert!(ValueType::Time.accepts_literal(&Literal::Time(EpochMs(1))));
        assert!(!ValueType::Node { kind: None }.accepts_literal(&Literal::Int(1)));
        assert_eq!(Literal::Int(5).placeholder("m"), Literal::Int(0));
        assert_eq!(
            float.placeholder("m"),
            Literal::Float(F64::new(0.0).unwrap())
        );
        assert_eq!(Literal::Bool(true).placeholder("m"), Literal::Bool(false));
        assert_eq!(
            Literal::Time(EpochMs(9)).placeholder("m"),
            Literal::Time(EpochMs(0))
        );
        assert_eq!(
            Literal::Text("s".into()).placeholder("m"),
            Literal::Text("m".into())
        );
        assert!(Literal::Int(1).same_kind(&Literal::Int(2)));
        assert!(!Literal::Int(1).same_kind(&Literal::Bool(true)));
        assert_eq!(Rev(1).next(), Rev(2));
        assert_eq!(
            NodeId(uuid::Uuid::from_u128(1)).to_string(),
            "00000000-0000-0000-0000-000000000001"
        );
    }

    #[test]
    fn provenance_limits() {
        assert!(Provenance::new("e1").validate().is_ok());
        assert!(Provenance::new("").validate().is_err());
        assert!(Provenance::new("x".repeat(257)).validate().is_err());
        let mut p = Provenance::new("e1");
        for i in 0..33 {
            p.attributes.insert(format!("k{i}"), "v".into());
        }
        assert!(p.validate().is_err());
        let mut p = Provenance::new("e1");
        p.attributes.insert(String::new(), "v".into());
        assert!(p.validate().is_err());
        let mut p = Provenance::new("e1");
        p.attributes.insert("k".into(), "v".repeat(1025));
        assert!(matches!(
            p.validate(),
            Err(OpError::TooLarge {
                field: "provenance"
            })
        ));
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_round_trip_validates_names_and_numbers() {
        let body = FactVersionBody {
            id: FactVersionId(uuid::Uuid::from_u128(7)),
            subject: NodeId(uuid::Uuid::from_u128(1)),
            predicate: PredicateName::new("p").unwrap(),
            object: FactObject::Literal(Literal::Float(F64::new(2.5).unwrap())),
            valid: Interval::since(EpochMs(-3)),
            tx_from: Rev(2),
            confidence: Confidence::new(0.5).unwrap(),
            evidence_count: 1,
            evidence_at_ms: EpochMs(9),
            cause: VersionCause::Asserted,
            prior: None,
            provenance: Provenance::new("e"),
            redaction: Some(RedactionMark {
                rev: Rev(3),
                object: false,
                source_id: true,
                attribute_keys: vec![],
            }),
        };
        let v = FactVersion {
            body: Arc::new(body),
            tx_to: Some(Rev(4)),
        };
        let json = serde_json::to_string(&v).unwrap();
        let back: FactVersion = serde_json::from_str(&json).unwrap();
        assert_eq!(back, v);
        assert!(serde_json::from_str::<PredicateName>("\"Bad\"").is_err());
        assert!(serde_json::from_str::<Confidence>("2.0").is_err());
        let rec = NamespaceRecord {
            id: NamespaceId(uuid::Uuid::from_u128(5)),
            name: NamespaceName::new("ns").unwrap(),
            created_at_ms: EpochMs(1),
            attributes: BTreeMap::new(),
        };
        let back: NamespaceRecord =
            serde_json::from_str(&serde_json::to_string(&rec).unwrap()).unwrap();
        assert_eq!(back, rec);
    }
}
