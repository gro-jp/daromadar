//! Lowercase hex for 32-byte digests, and the serde forms that store them as hex strings in JSON
//! (`runs.vendor_session`, `provider_profiles.last_selftest_report`).

const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Lowercase hex of `bytes`.
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// Exactly 64 lowercase hex digits → 32 bytes; anything else (upper case included) → `None`.
pub(crate) fn decode32(text: &str) -> Option<[u8; 32]> {
    let raw = text.as_bytes();
    if raw.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, pair) in raw.as_chunks::<2>().0.iter().enumerate() {
        out[i] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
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

/// `#[serde(with = "crate::hex::digest")]`: a `[u8; 32]` as 64 lowercase hex digits.
pub(crate) mod digest {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::encode(v))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let text = std::borrow::Cow::<'de, str>::deserialize(d)?;
        super::decode32(&text)
            .ok_or_else(|| serde::de::Error::custom("expected 64 lowercase hex digits"))
    }
}

/// `#[serde(with = "crate::hex::opt_digest")]`: an `Option<[u8; 32]>` as hex or `null`.
pub(crate) mod opt_digest {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(v: &Option<[u8; 32]>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(d) => s.serialize_str(&super::encode(d)),
            None => s.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<[u8; 32]>, D::Error> {
        let text = Option::<std::borrow::Cow<'de, str>>::deserialize(d)?;
        text.map(|t| {
            super::decode32(&t)
                .ok_or_else(|| serde::de::Error::custom("expected 64 lowercase hex digits"))
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Holder {
        #[serde(with = "digest")]
        a: [u8; 32],
        #[serde(with = "opt_digest")]
        b: Option<[u8; 32]>,
    }

    #[test]
    fn round_trip_and_rejects() {
        let bytes: [u8; 32] = std::array::from_fn(|i| u8::try_from(i * 7).unwrap());
        let text = encode(&bytes);
        assert_eq!(text.len(), 64);
        assert_eq!(decode32(&text), Some(bytes));
        assert_eq!(decode32(&text.to_ascii_uppercase()), None);
        assert_eq!(decode32(&text[..62]), None);
        assert_eq!(decode32(&format!("{}zz", &text[..62])), None);

        let h = Holder { a: bytes, b: None };
        let json = serde_json::to_string(&h).unwrap();
        assert_eq!(json, format!(r#"{{"a":"{text}","b":null}}"#));
        assert_eq!(serde_json::from_str::<Holder>(&json).unwrap(), h);
        let h2 = Holder {
            a: [0; 32],
            b: Some(bytes),
        };
        let json2 = serde_json::to_string(&h2).unwrap();
        assert_eq!(serde_json::from_str::<Holder>(&json2).unwrap(), h2);
        assert!(serde_json::from_str::<Holder>(r#"{"a":"00","b":null}"#).is_err());
        assert!(serde_json::from_str::<Holder>(&json2.replace(&text, "ZZ")).is_err());
    }
}
