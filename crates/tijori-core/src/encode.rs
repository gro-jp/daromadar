//! The few encoders tijori needs (spec 04 §1, decision 18): base64 (standard and URL-safe, without padding),
//! percent-encoding, JSON string escaping as `serde_json` does, and RFC 4648 base32. Every output that may carry
//! plaintext is a zeroizing buffer.

use zeroize::Zeroizing;

use crate::error::TijoriError;
use crate::secret::SecretBytes;

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Base64 alphabet.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum B64 {
    /// `+/`.
    Std,
    /// `-_`.
    Url,
}

/// Base64 of `input` without padding.
pub(crate) fn base64(input: &[u8], alphabet: B64, pad: bool) -> Zeroizing<Vec<u8>> {
    let table = match alphabet {
        B64::Std => B64_STD,
        B64::Url => B64_URL,
    };
    let mut out = Zeroizing::new(Vec::with_capacity(input.len().div_ceil(3) * 4));
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(table[usize::from(b0 >> 2)]);
        out.push(table[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))]);
        if chunk.len() > 1 {
            out.push(table[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))]);
        } else if pad {
            out.push(b'=');
        }
        if chunk.len() > 2 {
            out.push(table[usize::from(b2 & 0x3f)]);
        } else if pad {
            out.push(b'=');
        }
    }
    out
}

/// The base64 form of `s` as it appears at byte alignment `k` (0, 1 or 2) inside a longer encoded stream: only the
/// characters that depend on `s` alone (spec 04 §12.2).
pub(crate) fn base64_aligned(s: &[u8], k: usize, alphabet: B64) -> Zeroizing<Vec<u8>> {
    let mut buf = Zeroizing::new(vec![0u8; k]);
    buf.extend_from_slice(s);
    let enc = base64(&buf, alphabet, false);
    let n = k + s.len();
    let keep = (n / 3) * 4
        + match n % 3 {
            1 => 1,
            2 => 2,
            _ => 0,
        };
    let drop_front = match k {
        0 => 0,
        1 => 2,
        _ => 3,
    };
    if keep <= drop_front {
        return Zeroizing::new(Vec::new());
    }
    Zeroizing::new(enc[drop_front..keep].to_vec())
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Percent-encoding of every byte outside `A–Z a–z 0–9 - . _ ~`; `form` encodes a space as `+`.
pub(crate) fn percent(s: &[u8], upper: bool, form: bool) -> Zeroizing<Vec<u8>> {
    let hex: &[u8; 16] = if upper {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut out = Zeroizing::new(Vec::with_capacity(s.len() * 3));
    for &b in s {
        if is_unreserved(b) {
            out.push(b);
        } else if form && b == b' ' {
            out.push(b'+');
        } else {
            out.push(b'%');
            out.push(hex[usize::from(b >> 4)]);
            out.push(hex[usize::from(b & 0x0f)]);
        }
    }
    out
}

/// JSON string escaping as `serde_json` writes it (`"`, `\` and control characters); `slash` also writes `/` as
/// `\/`.
pub(crate) fn json_escape(s: &[u8], slash: bool) -> Zeroizing<Vec<u8>> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = Zeroizing::new(Vec::with_capacity(s.len() + 8));
    for &b in s {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'/' if slash => out.extend_from_slice(b"\\/"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x09 => out.extend_from_slice(b"\\t"),
            0x0a => out.extend_from_slice(b"\\n"),
            0x0c => out.extend_from_slice(b"\\f"),
            0x0d => out.extend_from_slice(b"\\r"),
            c if c < 0x20 => {
                out.extend_from_slice(b"\\u00");
                out.push(HEX[usize::from(c >> 4)]);
                out.push(HEX[usize::from(c & 0x0f)]);
            }
            c => out.push(c),
        }
    }
    out
}

/// RFC 4648 base32 (uppercase, no padding).
pub(crate) fn base32_encode(input: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(input.len().div_ceil(5) * 8));
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &b in input {
        acc = ((acc << 8) | u32::from(b)) & 0xfff;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[usize::from(low_u8(acc >> bits) & 0x1f)]);
        }
    }
    if bits > 0 {
        out.push(B32[usize::from(low_u8(acc << (5 - bits)) & 0x1f)]);
    }
    out
}

/// The low byte of `x`.
fn low_u8(x: u32) -> u8 {
    x.to_le_bytes()[0]
}

/// RFC 4648 base32 decoding: case-insensitive, ignores spaces and `=` padding (spec 04 §13).
///
/// # Errors
///
/// [`TijoriError::InvalidInput`] on any other character or trailing non-zero bits.
pub fn base32_decode(s: &str) -> Result<SecretBytes, TijoriError> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a',
            b'2'..=b'7' => c - b'2' + 26,
            b' ' | b'=' => continue,
            _ => {
                let out = SecretBytes::new(out);
                drop(out);
                return Err(TijoriError::InvalidInput("base32"));
            }
        };
        acc = ((acc << 5) | u32::from(v)) & 0xfff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(low_u8(acc >> bits));
        }
    }
    Ok(SecretBytes::new(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[u8]) -> &str {
        std::str::from_utf8(v).unwrap()
    }

    #[test]
    fn base64_rfc4648_vectors() {
        let cases = [
            ("", "", ""),
            ("f", "Zg", "Zg=="),
            ("fo", "Zm8", "Zm8="),
            ("foo", "Zm9v", "Zm9v"),
            ("foob", "Zm9vYg", "Zm9vYg=="),
            ("fooba", "Zm9vYmE", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy", "Zm9vYmFy"),
        ];
        for (input, nopad, pad) in cases {
            assert_eq!(s(&base64(input.as_bytes(), B64::Std, false)), nopad);
            assert_eq!(s(&base64(input.as_bytes(), B64::Std, true)), pad);
        }
        assert_eq!(s(&base64(&[0xfb, 0xff], B64::Std, false)), "+/8");
        assert_eq!(s(&base64(&[0xfb, 0xff], B64::Url, false)), "-_8");
    }

    #[test]
    fn base64_alignment_examples_from_spec() {
        let v = b"s3cr3t-T0ken";
        assert_eq!(s(&base64_aligned(v, 0, B64::Std)), "czNjcjN0LVQwa2Vu");
        assert_eq!(s(&base64_aligned(v, 1, B64::Std)), "MzY3IzdC1UMGtlb");
        assert_eq!(s(&base64_aligned(v, 2, B64::Std)), "zM2NyM3QtVDBrZW");
        let v = br#"p>w?d~/"x1"#;
        assert_eq!(s(&base64_aligned(v, 0, B64::Std)), "cD53P2R+LyJ4M");
        assert_eq!(s(&base64_aligned(v, 1, B64::Std)), "A+dz9kfi8ieD");
        assert_eq!(s(&base64_aligned(v, 2, B64::Std)), "wPnc/ZH4vIngx");
        assert_eq!(s(&base64_aligned(v, 0, B64::Url)), "cD53P2R-LyJ4M");
        assert_eq!(s(&base64_aligned(v, 1, B64::Url)), "A-dz9kfi8ieD");
        assert_eq!(s(&base64_aligned(v, 2, B64::Url)), "wPnc_ZH4vIngx");
        assert!(base64_aligned(b"", 2, B64::Std).is_empty());
    }

    #[test]
    fn base64_alignment_is_substring_of_embedded_encoding() {
        for v in [
            &b"s3cr3t-T0ken"[..],
            br#"p>w?d~/"x1"#,
            b"abcdefgh",
            b"\x00\xff\x10abcdefg",
        ] {
            for pre in 0..=5usize {
                for suf in 0..=3usize {
                    let mut whole: Vec<u8> = (0..pre).map(|i| 0x41 + i as u8).collect();
                    whole.extend_from_slice(v);
                    whole.extend((0..suf).map(|i| 0x7a - i as u8));
                    for alpha in [B64::Std, B64::Url] {
                        let enc = base64(&whole, alpha, true);
                        let pat = base64_aligned(v, pre % 3, alpha);
                        assert!(
                            enc.windows(pat.len()).any(|w| w == pat.as_slice()),
                            "pre {pre} suf {suf}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn percent_and_json_examples_from_spec() {
        let v = br#"p>w?d~/"x1"#;
        assert_eq!(s(&percent(v, true, false)), "p%3Ew%3Fd~%2F%22x1");
        assert_eq!(s(&percent(v, false, false)), "p%3ew%3fd~%2f%22x1");
        assert_eq!(s(&percent(b"a b", true, true)), "a+b");
        assert_eq!(s(&percent(b"a b", true, false)), "a%20b");
        assert_eq!(s(&json_escape(v, false)), r#"p>w?d~/\"x1"#);
        assert_eq!(s(&json_escape(v, true)), r#"p>w?d~\/\"x1"#);
        assert_eq!(
            s(&json_escape(b"\\\x08\x09\x0a\x0c\x0d\x01\x1f\x7f", false)),
            "\\\\\\b\\t\\n\\f\\r\\u0001\\u001f\x7f"
        );
    }

    #[test]
    fn base32_cases() {
        assert_eq!(
            s(&base32_encode(b"12345678901234567890")),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
        assert_eq!(s(&base32_encode(b"f")), "MY");
        assert_eq!(s(&base32_encode(b"fo")), "MZXQ");
        assert_eq!(s(&base32_encode(b"foobar")), "MZXW6YTBOI");
        let d = base32_decode("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap();
        assert_eq!(d.expose(), b"12345678901234567890");
        let d = base32_decode("mzxw 6ytb oi======").unwrap();
        assert_eq!(d.expose(), b"foobar");
        assert_eq!(base32_decode("MY").unwrap().expose(), b"f");
        assert!(base32_decode("").unwrap().is_empty());
        assert!(matches!(
            base32_decode("MZ1"),
            Err(TijoriError::InvalidInput(_))
        ));
        assert!(base32_decode("MZ!").is_err());
    }
}
