//! `TaintSet`: the fixed taint bits a run collects and never loses (spec 00 §15.1, spec 14 §6.2).
//!
//! The bit values are normative for every stored copy (`runs.taint`, `memory_notes.taint`, audit
//! `taint_after`, fixtures, the API). Bits are never reused or reassigned; a new taint kind takes
//! the next free bit (`1 << 5`) and extends [`TaintSet::KNOWN_BITS`].

use crate::canon;

/// A set of taint bits. A run's taint only grows: there is no remove, no `BitAnd`, no `Not`.
///
/// Serialised as the integer [`bits`](TaintSet::bits); deserialisation goes through
/// [`from_bits`](TaintSet::from_bits), so unknown bits are a decode error everywhere.
///
/// ```
/// use daromadar_types::TaintSet;
/// let mut taint = TaintSet::EMPTY;
/// taint |= TaintSet::HTTP | TaintSet::WEB;
/// assert!(taint.contains(TaintSet::WEB));
/// assert_eq!(taint.bits(), 0x0005);
/// assert_eq!(taint.names().collect::<Vec<_>>(), ["web", "http"]);
/// assert!(TaintSet::from_bits(0x0020).is_err());
/// ```
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TaintSet(u16);

/// Stored taint data with bits outside [`TaintSet::KNOWN_BITS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown taint bits {bits:#06x}")]
pub struct UnknownTaintBits {
    /// The bits that are not known (`input & !KNOWN_BITS`).
    pub bits: u16,
}

const NAMED: [(TaintSet, &str); 5] = [
    (TaintSet::WEB, "web"),
    (TaintSet::BROWSER, "browser"),
    (TaintSet::HTTP, "http"),
    (TaintSet::UNTRUSTED_MEMORY, "untrusted_memory"),
    (TaintSet::FILE_FROM_NETWORK, "file_from_network"),
];

impl TaintSet {
    /// No taint.
    pub const EMPTY: TaintSet = TaintSet(0);
    /// Web content of any kind reached the run (`0x0001`).
    pub const WEB: TaintSet = TaintSet(1 << 0);
    /// Page-derived browser content (`0x0002`).
    pub const BROWSER: TaintSet = TaintSet(1 << 1);
    /// An `http_request` result (`0x0004`).
    pub const HTTP: TaintSet = TaintSet(1 << 2);
    /// A quarantined memory item was returned (`0x0008`).
    pub const UNTRUSTED_MEMORY: TaintSet = TaintSet(1 << 3);
    /// Workspace files from the network or a tainted project volume (`0x0010`).
    pub const FILE_FROM_NETWORK: TaintSet = TaintSet(1 << 4);
    /// Every bit that has a meaning.
    pub const KNOWN_BITS: u16 = 0x001F;

    /// The raw bits.
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Builds a set from stored bits. Err if any bit outside [`Self::KNOWN_BITS`] is set. This is
    /// the only way to build a `TaintSet` from stored data.
    pub fn from_bits(bits: u16) -> Result<TaintSet, UnknownTaintBits> {
        let unknown = bits & !Self::KNOWN_BITS;
        if unknown == 0 {
            Ok(TaintSet(bits))
        } else {
            Err(UnknownTaintBits { bits: unknown })
        }
    }

    /// The union of both sets.
    pub const fn union(self, other: TaintSet) -> TaintSet {
        TaintSet(self.0 | other.0)
    }

    /// `true` if every bit of `other` is in `self`.
    pub const fn contains(self, other: TaintSet) -> bool {
        self.0 & other.0 == other.0
    }

    /// `true` if no bit is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The names of the set bits, in bit order: `"web"`, `"browser"`, `"http"`,
    /// `"untrusted_memory"`, `"file_from_network"`.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        NAMED
            .into_iter()
            .filter(move |(bit, _)| self.contains(*bit))
            .map(|(_, name)| name)
    }

    /// The canon value of this set: `U32(bits)` (spec 00 §10.5: a `u16` encodes as `U32`).
    pub fn to_canon(self) -> canon::Value<'static> {
        canon::Value::U32(u32::from(self.0))
    }
}

impl core::ops::BitOr for TaintSet {
    type Output = TaintSet;

    fn bitor(self, rhs: TaintSet) -> TaintSet {
        self.union(rhs)
    }
}

impl core::ops::BitOrAssign for TaintSet {
    fn bitor_assign(&mut self, rhs: TaintSet) {
        *self = self.union(rhs);
    }
}

impl serde::Serialize for TaintSet {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u16(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for TaintSet {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bits = u16::deserialize(deserializer)?;
        TaintSet::from_bits(bits).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn constants_have_fixed_bits() {
        assert_eq!(TaintSet::EMPTY.bits(), 0);
        assert_eq!(TaintSet::WEB.bits(), 0x01);
        assert_eq!(TaintSet::BROWSER.bits(), 0x02);
        assert_eq!(TaintSet::HTTP.bits(), 0x04);
        assert_eq!(TaintSet::UNTRUSTED_MEMORY.bits(), 0x08);
        assert_eq!(TaintSet::FILE_FROM_NETWORK.bits(), 0x10);
        let all = NAMED.iter().fold(TaintSet::EMPTY, |acc, (b, _)| acc | *b);
        assert_eq!(all.bits(), TaintSet::KNOWN_BITS);
    }

    #[test]
    fn unknown_bits_rejected() {
        assert_eq!(
            TaintSet::from_bits(0x20),
            Err(UnknownTaintBits { bits: 0x20 })
        );
        assert_eq!(
            TaintSet::from_bits(0x8001),
            Err(UnknownTaintBits { bits: 0x8000 })
        );
        assert_eq!(
            UnknownTaintBits { bits: 0x8000 }.to_string(),
            "unknown taint bits 0x8000"
        );
        assert_eq!(TaintSet::from_bits(0x1f).unwrap().bits(), 0x1f);
    }

    #[test]
    fn names_in_bit_order() {
        let all = TaintSet::from_bits(TaintSet::KNOWN_BITS).unwrap();
        assert_eq!(
            all.names().collect::<Vec<_>>(),
            [
                "web",
                "browser",
                "http",
                "untrusted_memory",
                "file_from_network"
            ]
        );
        assert_eq!(TaintSet::EMPTY.names().count(), 0);
        assert!(TaintSet::EMPTY.is_empty());
        assert!(!TaintSet::WEB.is_empty());
    }

    #[test]
    fn serde_as_integer() {
        let taint = TaintSet::BROWSER | TaintSet::WEB;
        assert_eq!(serde_json::to_string(&taint).unwrap(), "3");
        assert_eq!(serde_json::from_str::<TaintSet>("3").unwrap(), taint);
        assert!(serde_json::from_str::<TaintSet>("32").is_err());
        assert!(serde_json::from_str::<TaintSet>("32768").is_err());
        assert!(serde_json::from_str::<TaintSet>("65536").is_err());
        assert!(serde_json::from_str::<TaintSet>("\"web\"").is_err());
    }

    #[test]
    fn canon_value_is_u32() {
        assert_eq!(TaintSet::HTTP.to_canon(), canon::Value::U32(4));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]
        #[test]
        fn union_is_monotone(a in 0u16..=0x1f, b in 0u16..=0x1f) {
            let a = TaintSet::from_bits(a).unwrap();
            let b = TaintSet::from_bits(b).unwrap();
            let mut u = a | b;
            prop_assert!(u.contains(a));
            prop_assert!(u.contains(b));
            prop_assert_eq!(u, a.union(b));
            u |= a;
            prop_assert_eq!(u, a | b);
        }
    }
}
