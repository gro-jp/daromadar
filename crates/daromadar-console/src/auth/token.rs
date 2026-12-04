//! The local API token (spec 09 §3.7): `dmd1_` followed by the base64url (no padding) of 32 random bytes.
//!
//! The file `<data>/local-api.token` holds the token text and a newline. The stored and compared form is
//! `token_hash = SHA-256(token text)`, the 48 characters without the newline. [`LocalApiToken::generate`] is the
//! one place that makes a token, for `daromadar init` and its tests; [`hash_presented`] is the one place that
//! turns a presented bearer into the hash that `AuthStore::token_by_hash` looks up.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use daromadar_types::Entropy;
use sha2::{Digest, Sha256};
use std::fmt;
use zeroize::Zeroizing;

/// The token prefix, which lets secret scanners recognise it.
pub const LOCAL_TOKEN_PREFIX: &str = "dmd1_";
/// Characters after the prefix: base64url of 32 bytes without padding.
pub const LOCAL_TOKEN_BODY_LEN: usize = 43;
/// The length of [`LocalApiToken::display_prefix`].
pub const DISPLAY_PREFIX_LEN: usize = 8;

/// A freshly minted local API token. The text lives in zeroizing memory and `Debug` never prints it.
pub struct LocalApiToken(Zeroizing<String>);

impl LocalApiToken {
    /// Mints a token from 32 entropy bytes and returns it with its `token_hash`.
    pub fn generate(entropy: &dyn Entropy) -> (LocalApiToken, [u8; 32]) {
        let mut raw = Zeroizing::new([0u8; 32]);
        entropy.fill(&mut *raw);
        let mut text = Zeroizing::new(String::with_capacity(
            LOCAL_TOKEN_PREFIX.len() + LOCAL_TOKEN_BODY_LEN,
        ));
        text.push_str(LOCAL_TOKEN_PREFIX);
        URL_SAFE_NO_PAD.encode_string(raw.as_slice(), &mut text);
        let hash = sha256(text.as_bytes());
        (LocalApiToken(text), hash)
    }

    /// The token text, for the one atomic write of `<data>/local-api.token` and for clients.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// `api_tokens.display_prefix`: the first 8 characters after `dmd1_`.
    pub fn display_prefix(&self) -> &str {
        let start = LOCAL_TOKEN_PREFIX.len();
        self.0
            .get(start..start + DISPLAY_PREFIX_LEN)
            .unwrap_or_default()
    }
}

impl fmt::Debug for LocalApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalApiToken(<redacted>)")
    }
}

/// `true` when `text` has the token's shape: the prefix, then exactly 43 base64url characters.
pub fn is_well_formed(text: &str) -> bool {
    text.strip_prefix(LOCAL_TOKEN_PREFIX).is_some_and(|body| {
        body.len() == LOCAL_TOKEN_BODY_LEN
            && body
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    })
}

/// SHA-256 of a presented bearer, or `None` when it is not a well-formed local API token (no lookup is made).
pub fn hash_presented(presented: &str) -> Option<[u8; 32]> {
    is_well_formed(presented).then(|| sha256(presented.as_bytes()))
}

/// Compares two hashes without an early exit on the first differing byte.
pub fn hashes_equal(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let diff = a
        .iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::SeededEntropy;

    #[test]
    fn generated_token_shape_and_hash() {
        let (token, hash) = LocalApiToken::generate(&SeededEntropy::new(1));
        let text = token.expose();
        assert!(text.starts_with("dmd1_"));
        assert_eq!(text.len(), 48);
        assert!(is_well_formed(text));
        assert_eq!(hash_presented(text), Some(hash));
        assert_eq!(token.display_prefix(), &text[5..13]);
        assert_eq!(format!("{token:?}"), "LocalApiToken(<redacted>)");
        let (other, other_hash) = LocalApiToken::generate(&SeededEntropy::new(2));
        assert_ne!(other.expose(), text);
        assert!(!hashes_equal(&hash, &other_hash));
        assert!(hashes_equal(&hash, &hash));
    }

    #[test]
    fn malformed_bearers_are_not_hashed() {
        let good = format!("dmd1_{}", "A".repeat(43));
        assert!(hash_presented(&good).is_some());
        for bad in [
            String::new(),
            "dmd1_".into(),
            format!("dmd1_{}", "A".repeat(42)),
            format!("dmd1_{}", "A".repeat(44)),
            format!("dmd2_{}", "A".repeat(43)),
            format!("dmd1_{}=", "A".repeat(42)),
            format!("dmd1_{}+", "A".repeat(42)),
            format!("dmd1_{}é", "A".repeat(41)),
            format!("dmcp_{}", "A".repeat(43)),
        ] {
            assert_eq!(hash_presented(&bad), None, "{bad:?}");
        }
    }
}
