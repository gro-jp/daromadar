//! Plaintext holders (spec 04 §8.1): zeroized on drop, no `Clone`, `Display` or `Serialize`; `Debug` prints only
//! `<redacted len=N>` (spec 14 INV-02).

use std::fmt;

use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// A UTF-8 secret.
///
/// ```compile_fail
/// let s = tijori_core::SecretString::from("x");
/// let _ = s.clone();
/// ```
///
/// ```compile_fail
/// let s = tijori_core::SecretString::from("x");
/// let _ = format!("{s}");
/// ```
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    /// Takes ownership of `s` (no copy).
    pub fn new(s: String) -> Self {
        SecretString(Zeroizing::new(s))
    }

    /// The plaintext. Callers must not copy it into non-zeroizing storage they keep.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the value is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// An owned copy (crate-internal: deliveries and re-encryption).
    pub(crate) fn duplicate(&self) -> Self {
        SecretString::from(self.expose())
    }
}

impl From<String> for SecretString {
    fn from(s: String) -> Self {
        SecretString::new(s)
    }
}

impl From<&str> for SecretString {
    fn from(s: &str) -> Self {
        let mut owned = String::with_capacity(s.len());
        owned.push_str(s);
        SecretString::new(owned)
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<redacted len={}>", self.0.len())
    }
}

impl ZeroizeOnDrop for SecretString {}

/// Secret bytes.
///
/// ```compile_fail
/// let s = tijori_core::SecretBytes::from(vec![1u8]);
/// let _ = s.clone();
/// ```
pub struct SecretBytes(Zeroizing<Vec<u8>>);

impl SecretBytes {
    /// Takes ownership of `v` (no copy).
    pub fn new(v: Vec<u8>) -> Self {
        SecretBytes(Zeroizing::new(v))
    }

    /// The plaintext. Callers must not copy it into non-zeroizing storage they keep.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the value is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// An owned copy (crate-internal).
    pub(crate) fn duplicate(&self) -> Self {
        SecretBytes::from(self.expose())
    }
}

impl From<Vec<u8>> for SecretBytes {
    fn from(v: Vec<u8>) -> Self {
        SecretBytes::new(v)
    }
}

impl From<&[u8]> for SecretBytes {
    fn from(v: &[u8]) -> Self {
        SecretBytes::new(v.to_vec())
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<redacted len={}>", self.0.len())
    }
}

impl ZeroizeOnDrop for SecretBytes {}

/// Converts bytes to a `SecretString` without leaving a non-zeroized copy behind on failure.
pub(crate) fn secret_string_from_utf8(bytes: &[u8]) -> Option<SecretString> {
    match String::from_utf8(bytes.to_vec()) {
        Ok(s) => Some(SecretString::new(s)),
        Err(e) => {
            let mut v = e.into_bytes();
            v.zeroize();
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_not_clone_debug_redacted() {
        let s = SecretString::from("hunter2hunter2");
        assert_eq!(format!("{s:?}"), "<redacted len=14>");
        assert_eq!(s.expose(), "hunter2hunter2");
        assert_eq!(s.len(), 14);
        assert!(!s.is_empty());
        assert_eq!(s.duplicate().expose(), "hunter2hunter2");
        let b = SecretBytes::from(&b"\x00\x01"[..]);
        assert_eq!(format!("{b:?}"), "<redacted len=2>");
        assert_eq!(b.expose(), b"\x00\x01");
        assert_eq!(b.len(), 2);
        assert!(!b.is_empty());
        assert_eq!(b.duplicate().expose(), b"\x00\x01");
        assert!(SecretString::from(String::new()).is_empty());
        assert!(SecretBytes::from(Vec::new()).is_empty());
        assert_eq!(secret_string_from_utf8(b"ok").unwrap().expose(), "ok");
        assert!(secret_string_from_utf8(&[0xff, 0xfe]).is_none());
    }
}
