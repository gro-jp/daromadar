//! Lowercase hexadecimal helpers (no external crate; spec 00 row 17 lists none for hex).

const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Appends the lowercase hex form of `bytes` to `out`.
pub(crate) fn encode_into(bytes: &[u8], out: &mut String) {
    out.reserve(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
}

/// The lowercase hex form of `bytes`.
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    encode_into(bytes, &mut out);
    out
}

/// Decodes exactly `N` bytes from strict lowercase hex. Returns `None` for a wrong
/// length, an uppercase digit or any other character.
pub(crate) fn decode_lower<const N: usize>(text: &str) -> Option<[u8; N]> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let bytes = [0x00, 0x01, 0xab, 0xff];
        let text = encode(&bytes);
        assert_eq!(text, "0001abff");
        assert_eq!(decode_lower::<4>(&text), Some(bytes));
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(decode_lower::<2>("abc"), None);
        assert_eq!(decode_lower::<2>("ABCD"), None);
        assert_eq!(decode_lower::<2>("zz00"), None);
        assert_eq!(decode_lower::<2>("00g0"), None);
    }
}
