//! Shapes shared by several `/api/v1` resources: pages, digests and taint names (spec 09 §7.1, §7.3).

use serde::{Deserialize, Serialize};
use std::fmt;

/// The default `?limit=` of a paged list (spec 09 §7.1).
pub const DEFAULT_PAGE_LIMIT: u32 = 50;
/// The largest `?limit=` of a paged list (spec 09 §7.1).
pub const MAX_PAGE_LIMIT: u32 = 200;
/// The longest opaque cursor the API accepts.
pub const MAX_CURSOR_LEN: usize = 512;

/// One page of a list: `{"items": [...], "next_cursor": "…" | null}` (spec 09 §7.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    /// The items of this page, in the list's order.
    pub items: Vec<T>,
    /// The opaque base64url cursor of the next page, `None` on the last page.
    pub next_cursor: Option<String>,
}

/// A SHA-256 digest, written `"sha256:<64 lowercase hex>"` on the wire (spec 09 §7.3 `call_digest`).
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub struct Sha256Digest(pub [u8; 32]);

const DIGEST_PREFIX: &str = "sha256:";
const HEX: &[u8; 16] = b"0123456789abcdef";

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(DIGEST_PREFIX)?;
        for b in self.0 {
            let pair = [HEX[usize::from(b >> 4)], HEX[usize::from(b & 0x0f)]];
            f.write_str(std::str::from_utf8(&pair).map_err(|_| fmt::Error)?)?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A string that is not `"sha256:"` followed by 64 lowercase hex digits. The message never echoes the input.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid digest: expected \"sha256:\" followed by 64 lowercase hex digits")]
pub struct InvalidDigest;

impl std::str::FromStr for Sha256Digest {
    type Err = InvalidDigest;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let hex = s.strip_prefix(DIGEST_PREFIX).ok_or(InvalidDigest)?;
        let bytes = hex.as_bytes();
        if bytes.len() != 64 {
            return Err(InvalidDigest);
        }
        let nibble = |c: u8| match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            _ => Err(InvalidDigest),
        };
        let mut out = [0u8; 32];
        for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
            out[i] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
        }
        Ok(Self(out))
    }
}

impl Serialize for Sha256Digest {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Serde for a [`TaintSet`] as the list of its bit names, `["web", "http"]` (spec 09 §7.3), for use with
/// `#[serde(with = "taint_names")]`. Unknown names are an error, as unknown bits are (spec 00 §15.1).
pub mod taint_names {
    use daromadar_types::TaintSet;
    use serde::{Deserialize, Deserializer, Serializer};

    const BITS: [TaintSet; 5] = [
        TaintSet::WEB,
        TaintSet::BROWSER,
        TaintSet::HTTP,
        TaintSet::UNTRUSTED_MEMORY,
        TaintSet::FILE_FROM_NETWORK,
    ];

    /// The set of one name, `None` for a name `TaintSet` does not define.
    pub fn bit_of(name: &str) -> Option<TaintSet> {
        BITS.into_iter()
            .find(|bit| bit.names().next() == Some(name))
    }

    /// Writes the names in bit order.
    pub fn serialize<S: Serializer>(set: &TaintSet, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(set.names())
    }

    /// Reads a list of names; an unknown name fails with a message that does not echo it.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<TaintSet, D::Error> {
        let names = Vec::<std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        names.iter().try_fold(TaintSet::EMPTY, |set, name| {
            bit_of(name)
                .map(|bit| set | bit)
                .ok_or_else(|| serde::de::Error::custom("unknown taint name"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::TaintSet;

    #[test]
    fn digest_round_trip_and_rejections() {
        let d = Sha256Digest([0xab; 32]);
        let text = serde_json::to_string(&d).unwrap();
        assert_eq!(text, format!("\"sha256:{}\"", "ab".repeat(32)));
        assert_eq!(serde_json::from_str::<Sha256Digest>(&text).unwrap(), d);
        assert_eq!(format!("{d:?}"), format!("sha256:{}", "ab".repeat(32)));
        for bad in [
            "ab".repeat(32),
            format!("sha256:{}", "AB".repeat(32)),
            format!("sha256:{}", "ab".repeat(31)),
            format!("sha256:{}zz", "ab".repeat(31)),
            format!("sha1:{}", "ab".repeat(32)),
        ] {
            assert_eq!(bad.parse::<Sha256Digest>(), Err(InvalidDigest), "{bad}");
        }
        let err = serde_json::from_str::<Sha256Digest>("\"sha256:SECRETVALUE\"").unwrap_err();
        assert!(!err.to_string().contains("SECRETVALUE"));
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct T {
        #[serde(with = "taint_names")]
        taint: TaintSet,
    }

    #[test]
    fn taint_names_round_trip() {
        let t = T {
            taint: TaintSet::WEB | TaintSet::FILE_FROM_NETWORK,
        };
        let text = serde_json::to_string(&t).unwrap();
        assert_eq!(text, r#"{"taint":["web","file_from_network"]}"#);
        assert_eq!(serde_json::from_str::<T>(&text).unwrap(), t);
        let all: T = serde_json::from_str(
            r#"{"taint":["http","browser","untrusted_memory","web","file_from_network","web"]}"#,
        )
        .unwrap();
        assert_eq!(all.taint.bits(), TaintSet::KNOWN_BITS);
        assert!(
            serde_json::from_str::<T>(r#"{"taint":[]}"#)
                .unwrap()
                .taint
                .is_empty()
        );
        let err = serde_json::from_str::<T>(r#"{"taint":["evil_bit"]}"#).unwrap_err();
        assert!(!err.to_string().contains("evil_bit"));
        assert_eq!(taint_names::bit_of("nope"), None);
    }
}
