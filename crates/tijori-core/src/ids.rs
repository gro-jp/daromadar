//! Identifiers and validated names (spec 04 §3, §6, §8.1).

use std::fmt;

use crate::error::TijoriError;

macro_rules! uuid_id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub uuid::Uuid);

        impl $name {
            /// The 16 raw bytes (the canon encoding of the id).
            pub fn as_bytes(&self) -> &[u8; 16] {
                self.0.as_bytes()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }
    };
}

uuid_id!(
    /// A vault (UUIDv7 from the injected `IdGen`).
    VaultId
);
uuid_id!(
    /// An opaque host scope (the daromadar host passes its workspace id).
    ScopeId
);
uuid_id!(
    /// A key slot.
    SlotId
);

impl ScopeId {
    /// The nil UUID, the CLI's default scope (spec 04 decision 1).
    pub const DEFAULT: ScopeId = ScopeId(uuid::Uuid::nil());
}

/// A secret handle `vault://<namespace>/<key>`, validated and immutable.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle(String);

const HANDLE_PREFIX: &str = "vault://";

fn is_ns_char(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
}

fn is_key_char(b: u8) -> bool {
    is_ns_char(b) || b == b'.'
}

fn is_first(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

impl Handle {
    /// Parses `^vault://[a-z0-9][a-z0-9_-]{0,62}/[a-z0-9][a-z0-9_.-]{0,126}$`.
    ///
    /// # Errors
    ///
    /// [`TijoriError::InvalidHandle`] on any mismatch.
    pub fn parse(s: &str) -> Result<Self, TijoriError> {
        let rest = s
            .strip_prefix(HANDLE_PREFIX)
            .ok_or(TijoriError::InvalidHandle)?;
        let (ns, key) = rest.split_once('/').ok_or(TijoriError::InvalidHandle)?;
        let ok = |part: &str, max: usize, tail: fn(u8) -> bool| {
            let b = part.as_bytes();
            !b.is_empty() && b.len() <= max && is_first(b[0]) && b[1..].iter().all(|&c| tail(c))
        };
        if ok(ns, 63, is_ns_char) && ok(key, 127, is_key_char) {
            Ok(Handle(s.to_owned()))
        } else {
            Err(TijoriError::InvalidHandle)
        }
    }

    /// The full handle text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The namespace part.
    pub fn namespace(&self) -> &str {
        let rest = &self.0[HANDLE_PREFIX.len()..];
        rest.split_once('/').map_or(rest, |(ns, _)| ns)
    }

    /// The key part.
    pub fn key(&self) -> &str {
        let rest = &self.0[HANDLE_PREFIX.len()..];
        rest.split_once('/').map_or("", |(_, k)| k)
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A host sub-key label, `^[a-z0-9][a-z0-9._-]{0,63}/v[0-9]{1,4}$` (spec 04 §6). No normalisation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostKeyLabel(String);

impl HostKeyLabel {
    /// Parses a label.
    ///
    /// # Errors
    ///
    /// [`TijoriError::InvalidHostKeyLabel`] on any mismatch.
    pub fn parse(s: &str) -> Result<Self, TijoriError> {
        let (name, ver) = s.rsplit_once('/').ok_or(TijoriError::InvalidHostKeyLabel)?;
        let n = name.as_bytes();
        let name_ok = !n.is_empty()
            && n.len() <= 64
            && is_first(n[0])
            && n[1..].iter().all(|&c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'_' || c == b'-'
            });
        let v = ver.as_bytes();
        let ver_ok =
            v.len() >= 2 && v.len() <= 5 && v[0] == b'v' && v[1..].iter().all(u8::is_ascii_digit);
        if name_ok && ver_ok {
            Ok(HostKeyLabel(s.to_owned()))
        } else {
            Err(TijoriError::InvalidHostKeyLabel)
        }
    }

    /// The label text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HostKeyLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An HTTP header name for `ApiKeyHeader` secrets: RFC 9110 token characters, stored lowercase, 1..=64 bytes, not
/// one of the hop-by-hop or framing headers (spec 04 §8.1).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeaderName(String);

const REFUSED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "te",
    "trailer",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
];

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

impl HeaderName {
    /// Validates and lowercases a header name.
    ///
    /// # Errors
    ///
    /// [`TijoriError::InvalidInput`] when empty, longer than 64 bytes, not a token, or a refused name.
    pub fn parse(s: &str) -> Result<Self, TijoriError> {
        let b = s.as_bytes();
        if b.is_empty() || b.len() > 64 || !b.iter().all(|&c| is_tchar(c)) {
            return Err(TijoriError::InvalidInput("header name"));
        }
        let lower = s.to_ascii_lowercase();
        if REFUSED_HEADERS.contains(&lower.as_str()) {
            return Err(TijoriError::InvalidInput("header name refused"));
        }
        Ok(HeaderName(lower))
    }

    /// The lowercase name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The `authorization` header (Bearer and Basic deliveries).
    pub(crate) fn authorization() -> Self {
        HeaderName("authorization".to_owned())
    }
}

impl fmt::Display for HeaderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_parse_accepts_and_rejects() {
        let h = Handle::parse("vault://github/deploy_token").unwrap();
        assert_eq!(h.namespace(), "github");
        assert_eq!(h.key(), "deploy_token");
        assert_eq!(h.as_str(), "vault://github/deploy_token");
        assert_eq!(h.to_string(), "vault://github/deploy_token");
        assert!(Handle::parse("vault://a/b.c-d_e").is_ok());
        let ns63 = format!("vault://{}/k", "a".repeat(63));
        assert!(Handle::parse(&ns63).is_ok());
        let ns64 = format!("vault://{}/k", "a".repeat(64));
        assert!(Handle::parse(&ns64).is_err());
        let key127 = format!("vault://n/{}", "k".repeat(127));
        assert!(Handle::parse(&key127).is_ok());
        let key128 = format!("vault://n/{}", "k".repeat(128));
        assert!(Handle::parse(&key128).is_err());
        for bad in [
            "",
            "vault://",
            "vault://ns",
            "vault://ns/",
            "vault:///k",
            "vault://Ns/k",
            "vault://ns/K",
            "vault://-ns/k",
            "vault://ns/.k",
            "vault://n.s/k",
            "vault://ns/k/x",
            "http://ns/k",
            "vault://ns/k ",
        ] {
            assert!(Handle::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn host_key_label_validation() {
        for ok in [
            "example.audit-checkpoint/v1",
            "daromadar.audit-checkpoint-sign/v1",
            "daromadar.control-mac/v1",
            "a/v1234",
        ] {
            assert_eq!(HostKeyLabel::parse(ok).unwrap().as_str(), ok);
        }
        for bad in [
            "daromadar.audit.checkpoint-sign.v1",
            "Daromadar.audit/v1",
            "daromadar.audit/v12345",
            "host/x/v1",
            "/v1",
            "a/v",
            "a/1",
            "-a/v1",
            &format!("{}/v1", "a".repeat(65)),
        ] {
            assert!(
                matches!(
                    HostKeyLabel::parse(bad),
                    Err(TijoriError::InvalidHostKeyLabel)
                ),
                "{bad}"
            );
        }
        let max = format!("{}/v1", "a".repeat(64));
        assert!(HostKeyLabel::parse(&max).is_ok());
        assert_eq!(HostKeyLabel::parse("x/v1").unwrap().to_string(), "x/v1");
    }

    #[test]
    fn header_name_parse() {
        assert_eq!(
            HeaderName::parse("X-Api-Key").unwrap().as_str(),
            "x-api-key"
        );
        assert_eq!(
            HeaderName::parse("X-Api-Key").unwrap().to_string(),
            "x-api-key"
        );
        for refused in REFUSED_HEADERS {
            assert!(HeaderName::parse(refused).is_err(), "{refused}");
            assert!(HeaderName::parse(&refused.to_ascii_uppercase()).is_err());
        }
        assert!(HeaderName::parse("").is_err());
        assert!(HeaderName::parse(&"a".repeat(65)).is_err());
        assert!(HeaderName::parse(&"a".repeat(64)).is_ok());
        assert!(HeaderName::parse("x api").is_err());
        assert!(HeaderName::parse("x:api").is_err());
        assert!(HeaderName::parse("ä").is_err());
    }

    #[test]
    fn ids_display_and_bytes() {
        let u = uuid::Uuid::from_bytes([1; 16]);
        assert_eq!(VaultId(u).as_bytes(), &[1; 16]);
        assert_eq!(ScopeId::DEFAULT.0, uuid::Uuid::nil());
        assert_eq!(
            SlotId(u).to_string(),
            "01010101-0101-0101-0101-010101010101"
        );
    }
}
