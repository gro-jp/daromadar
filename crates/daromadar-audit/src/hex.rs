//! Digests and key ids as lowercase hex strings (spec 08 §3.3 rule 2: "Digests are lowercase hex").
//!
//! The crate writes its own few lines of hex instead of adding a dependency for them.

use std::fmt;
use std::str::FromStr;

const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// The lowercase hex form of `bytes`.
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// Decodes exactly `N` bytes from strict lowercase hex; `None` for a wrong length or any other character.
pub(crate) fn decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    let raw = text.as_bytes();
    if raw.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    let (pairs, _) = raw.as_chunks::<2>();
    for (slot, [hi, lo]) in out.iter_mut().zip(pairs) {
        *slot = (nibble(*hi)? << 4) | nibble(*lo)?;
    }
    Some(out)
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

/// A text that is not the expected number of lowercase hex digits.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("expected {digits} lowercase hex digits")]
pub struct ParseHexError {
    /// How many digits were expected.
    pub digits: usize,
}

macro_rules! hex_bytes {
    ($(#[$meta:meta])* $name:ident, $len:literal) => {
        $(#[$meta])*
        #[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub [u8; $len]);

        impl $name {
            /// The raw bytes.
            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }
        }

        impl From<[u8; $len]> for $name {
            fn from(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&encode(&self.0))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self)
            }
        }

        impl FromStr for $name {
            type Err = ParseHexError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                decode::<$len>(s).map(Self).ok_or(ParseHexError { digits: $len * 2 })
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&encode(&self.0))
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

hex_bytes!(
    /// A SHA-256 digest, written as 64 lowercase hex digits (`call_digest`, `entry_hash`, `policy_hash`, …).
    HexDigest,
    32
);

hex_bytes!(
    /// A checkpoint signing key id, `SHA-256(public_key)[0..8]`, written as 16 lowercase hex digits (spec 08 §7.1).
    HexKeyId,
    8
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_round_trips_as_lowercase_hex() {
        let d = HexDigest([0xab; 32]);
        let text = d.to_string();
        assert_eq!(text, "ab".repeat(32));
        assert_eq!(text.parse::<HexDigest>(), Ok(d));
        assert_eq!(format!("{d:?}"), format!("HexDigest({})", "ab".repeat(32)));
        assert_eq!(d.as_bytes(), &[0xab; 32]);
        assert_eq!(HexDigest::from([1; 32]), HexDigest([1; 32]));
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(json, format!("\"{}\"", "ab".repeat(32)));
        assert_eq!(serde_json::from_str::<HexDigest>(&json).unwrap(), d);
    }

    #[test]
    fn key_id_round_trips() {
        let k = HexKeyId([0x30, 0x97, 0xe2, 0xde, 0xe2, 0xcb, 0x4a, 0x34]);
        assert_eq!(k.to_string(), "3097e2dee2cb4a34");
        assert_eq!("3097e2dee2cb4a34".parse::<HexKeyId>(), Ok(k));
        assert_eq!(
            serde_json::from_str::<HexKeyId>("\"3097e2dee2cb4a34\"").unwrap(),
            k
        );
    }

    #[test]
    fn rejects_uppercase_short_and_foreign_text() {
        assert_eq!(
            "AB".repeat(32).parse::<HexDigest>(),
            Err(ParseHexError { digits: 64 })
        );
        assert!("ab".parse::<HexDigest>().is_err());
        assert!("zz".repeat(8).parse::<HexKeyId>().is_err());
        assert!("0g".repeat(8).parse::<HexKeyId>().is_err());
        let err = serde_json::from_str::<HexKeyId>("\"00\"").unwrap_err();
        assert!(err.to_string().contains("expected 16 lowercase hex digits"));
        assert!(serde_json::from_str::<HexKeyId>("7").is_err());
    }
}
