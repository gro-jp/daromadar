//! Secret kinds and material (spec 04 §8.1) and the material encoding that is encrypted.

use zeroize::Zeroizing;

use crate::canon::{CanonError, Reader, Writer};
use crate::encode;
use crate::error::{LimitWhat, TijoriError};
use crate::ids::HeaderName;
use crate::secret::{SecretBytes, SecretString, secret_string_from_utf8};

/// Largest material encoding (spec 04 §20).
pub(crate) const MAX_MATERIAL: usize = 64 * 1024;
/// Largest `Opaque` value.
pub(crate) const MAX_OPAQUE: usize = 16 * 1024;

/// A secret's kind. The kind code is bound into the AAD (spec 04 §7.2 tag 7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretKind {
    /// Code 1: `authorization: Bearer <token>`.
    BearerToken,
    /// Code 2: `<header>: <value>`.
    ApiKeyHeader {
        /// The header the value goes into.
        header: HeaderName,
    },
    /// Code 3: `authorization: Basic …`.
    BasicAuth,
    /// Code 4: username, password and optional TOTP for browser fills.
    WebLogin,
    /// Code 5: OAuth2 refresh token with an optional cached access token.
    OAuth2Refresh,
    /// Code 6: opaque bytes, environment variables only.
    Opaque,
}

impl SecretKind {
    /// The kind code (1–6).
    pub fn code(&self) -> u8 {
        match self {
            SecretKind::BearerToken => 1,
            SecretKind::ApiKeyHeader { .. } => 2,
            SecretKind::BasicAuth => 3,
            SecretKind::WebLogin => 4,
            SecretKind::OAuth2Refresh => 5,
            SecretKind::Opaque => 6,
        }
    }

    /// The fixed kind name (`bearer`, `api-key`, `basic`, `web-login`, `oauth2`, `opaque`).
    pub fn name(&self) -> &'static str {
        kind_name(self.code())
    }

    /// Rebuilds a kind from its code and kind param.
    pub(crate) fn from_code(code: u8, param: &str) -> Option<SecretKind> {
        Some(match code {
            1 => SecretKind::BearerToken,
            2 => SecretKind::ApiKeyHeader {
                header: HeaderName::parse(param).ok()?,
            },
            3 => SecretKind::BasicAuth,
            4 => SecretKind::WebLogin,
            5 => SecretKind::OAuth2Refresh,
            6 => SecretKind::Opaque,
            _ => return None,
        })
    }
}

/// The kind name of a code (`"unknown"` outside 1–6).
pub(crate) fn kind_name(code: u8) -> &'static str {
    match code {
        1 => "bearer",
        2 => "api-key",
        3 => "basic",
        4 => "web-login",
        5 => "oauth2",
        6 => "opaque",
        _ => "unknown",
    }
}

/// TOTP hash algorithm (spec 04 §13).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TotpAlgorithm {
    /// HMAC-SHA1.
    Sha1 = 1,
    /// HMAC-SHA256.
    Sha256 = 2,
    /// HMAC-SHA512.
    Sha512 = 3,
}

impl TotpAlgorithm {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Sha1),
            2 => Some(Self::Sha256),
            3 => Some(Self::Sha512),
            _ => None,
        }
    }
}

/// A TOTP configuration. The seed never leaves the vault; codes are computed only inside `TotpSink`.
pub struct TotpConfig {
    /// The shared seed.
    pub seed: SecretBytes,
    /// Hash algorithm.
    pub algorithm: TotpAlgorithm,
    /// Code length, 6..=8.
    pub digits: u8,
    /// Time step in seconds, 1..=300.
    pub period_s: u32,
}

impl std::fmt::Debug for TotpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TotpConfig {{ seed: {:?}, algorithm: {:?}, digits: {}, period_s: {} }}",
            self.seed, self.algorithm, self.digits, self.period_s
        )
    }
}

impl zeroize::ZeroizeOnDrop for TotpConfig {}

impl TotpConfig {
    /// Checks digits 6..=8, period 1..=300 s and seed 10..=128 bytes.
    pub(crate) fn validate(&self) -> Result<(), TijoriError> {
        if !(6..=8).contains(&self.digits) {
            return Err(TijoriError::InvalidInput("totp digits"));
        }
        if !(1..=300).contains(&self.period_s) {
            return Err(TijoriError::InvalidInput("totp period"));
        }
        if !(10..=128).contains(&self.seed.len()) {
            return Err(TijoriError::InvalidInput("totp seed length"));
        }
        Ok(())
    }

    fn duplicate(&self) -> Self {
        TotpConfig {
            seed: self.seed.duplicate(),
            algorithm: self.algorithm,
            digits: self.digits,
            period_s: self.period_s,
        }
    }

    fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut w = Writer::new("tijori.totp.v1");
        w.u8(2, self.algorithm as u8)
            .u8(3, self.digits)
            .u32(4, self.period_s)
            .bytes(5, self.seed.expose());
        w.finish()
    }

    fn decode(data: &[u8]) -> Result<Self, CanonError> {
        let mut r = Reader::open(data, "tijori.totp.v1", 1024)?;
        let algorithm = TotpAlgorithm::from_u8(r.u8(2)?).ok_or(CanonError::Value)?;
        let digits = r.u8(3)?;
        let period_s = r.u32(4)?;
        let seed = SecretBytes::from(r.field(5)?);
        r.finish()?;
        Ok(TotpConfig {
            seed,
            algorithm,
            digits,
            period_s,
        })
    }
}

/// A secret's plaintext. No `Clone`, no `Serialize`; `Debug` prints only the kind.
///
/// ```compile_fail
/// fn f(m: tijori_core::SecretMaterial) { let _ = m.clone(); }
/// ```
pub enum SecretMaterial {
    /// Kind 1.
    BearerToken {
        /// The token.
        token: SecretString,
    },
    /// Kind 2.
    ApiKeyHeader {
        /// The header value.
        value: SecretString,
    },
    /// Kind 3.
    BasicAuth {
        /// User name.
        username: SecretString,
        /// Password.
        password: SecretString,
    },
    /// Kind 4.
    WebLogin {
        /// User name.
        username: SecretString,
        /// Password.
        password: SecretString,
        /// Optional TOTP configuration.
        totp: Option<TotpConfig>,
    },
    /// Kind 5.
    OAuth2Refresh {
        /// Client id.
        client_id: SecretString,
        /// Optional client secret.
        client_secret: Option<SecretString>,
        /// Refresh token.
        refresh_token: SecretString,
        /// Cached access token.
        access_token: Option<SecretString>,
        /// Expiry of the access token (epoch ms).
        access_expires_at_ms: Option<i64>,
    },
    /// Kind 6.
    Opaque {
        /// The bytes (at most 16 KiB).
        bytes: SecretBytes,
    },
}

impl zeroize::ZeroizeOnDrop for SecretMaterial {}

impl std::fmt::Debug for SecretMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            SecretMaterial::BearerToken { .. } => "BearerToken",
            SecretMaterial::ApiKeyHeader { .. } => "ApiKeyHeader",
            SecretMaterial::BasicAuth { .. } => "BasicAuth",
            SecretMaterial::WebLogin { .. } => "WebLogin",
            SecretMaterial::OAuth2Refresh { .. } => "OAuth2Refresh",
            SecretMaterial::Opaque { .. } => "Opaque",
        };
        write!(f, "SecretMaterial::{name}(<redacted>)")
    }
}

fn opt_str(s: Option<&SecretString>) -> &[u8] {
    s.map_or(&[][..], |s| s.expose().as_bytes())
}

fn read_secret(r: &mut Reader<'_>, tag: u8) -> Result<SecretString, CanonError> {
    secret_string_from_utf8(r.field(tag)?).ok_or(CanonError::Value)
}

fn read_opt_secret(r: &mut Reader<'_>, tag: u8) -> Result<Option<SecretString>, CanonError> {
    let v = r.field(tag)?;
    if v.is_empty() {
        Ok(None)
    } else {
        secret_string_from_utf8(v)
            .map(Some)
            .ok_or(CanonError::Value)
    }
}

impl SecretMaterial {
    /// The kind code of this material.
    pub fn kind_code(&self) -> u8 {
        match self {
            SecretMaterial::BearerToken { .. } => 1,
            SecretMaterial::ApiKeyHeader { .. } => 2,
            SecretMaterial::BasicAuth { .. } => 3,
            SecretMaterial::WebLogin { .. } => 4,
            SecretMaterial::OAuth2Refresh { .. } => 5,
            SecretMaterial::Opaque { .. } => 6,
        }
    }

    /// The kind param for this material under `kind` (spec 04 §7.2 tag 8).
    pub(crate) fn kind_param(&self, kind: &SecretKind) -> String {
        match (kind, self) {
            (SecretKind::ApiKeyHeader { header }, _) => header.as_str().to_owned(),
            (_, SecretMaterial::WebLogin { totp: Some(_), .. }) => "totp".to_owned(),
            _ => String::new(),
        }
    }

    /// Validates the material against `kind` and the size limits.
    pub(crate) fn validate(&self, kind: &SecretKind) -> Result<(), TijoriError> {
        if self.kind_code() != kind.code() {
            return Err(TijoriError::InvalidInput("material does not match kind"));
        }
        match self {
            SecretMaterial::Opaque { bytes } if bytes.len() > MAX_OPAQUE => {
                Err(TijoriError::Limits(LimitWhat::Material))
            }
            SecretMaterial::WebLogin { totp: Some(t), .. } => t.validate(),
            _ => Ok(()),
        }
    }

    /// The material encoding (encrypted only).
    pub(crate) fn encode(&self) -> Result<Zeroizing<Vec<u8>>, TijoriError> {
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, self.kind_code());
        match self {
            SecretMaterial::BearerToken { token } => {
                w.str(3, token.expose());
            }
            SecretMaterial::ApiKeyHeader { value } => {
                w.str(3, value.expose());
            }
            SecretMaterial::BasicAuth { username, password } => {
                w.str(3, username.expose()).str(4, password.expose());
            }
            SecretMaterial::WebLogin {
                username,
                password,
                totp,
            } => {
                let t = totp.as_ref().map(TotpConfig::encode);
                w.str(3, username.expose())
                    .str(4, password.expose())
                    .bytes(5, t.as_ref().map_or(&[][..], |t| t.as_slice()));
            }
            SecretMaterial::OAuth2Refresh {
                client_id,
                client_secret,
                refresh_token,
                access_token,
                access_expires_at_ms,
            } => {
                w.str(3, client_id.expose())
                    .bytes(4, opt_str(client_secret.as_ref()))
                    .str(5, refresh_token.expose())
                    .bytes(6, opt_str(access_token.as_ref()));
                match access_expires_at_ms {
                    Some(t) => w.i64(7, *t),
                    None => w.bytes(7, &[]),
                };
            }
            SecretMaterial::Opaque { bytes } => {
                w.bytes(3, bytes.expose());
            }
        }
        let out = w.finish();
        if out.len() > MAX_MATERIAL {
            return Err(TijoriError::Limits(LimitWhat::Material));
        }
        Ok(out)
    }

    /// Decodes a material encoding.
    pub(crate) fn decode(data: &[u8]) -> Result<SecretMaterial, CanonError> {
        let mut r = Reader::open(data, "tijori.material.v1", MAX_MATERIAL)?;
        let kind = r.u8(2)?;
        let m = match kind {
            1 => SecretMaterial::BearerToken {
                token: read_secret(&mut r, 3)?,
            },
            2 => SecretMaterial::ApiKeyHeader {
                value: read_secret(&mut r, 3)?,
            },
            3 => SecretMaterial::BasicAuth {
                username: read_secret(&mut r, 3)?,
                password: read_secret(&mut r, 4)?,
            },
            4 => {
                let username = read_secret(&mut r, 3)?;
                let password = read_secret(&mut r, 4)?;
                let t = r.field(5)?;
                let totp = if t.is_empty() {
                    None
                } else {
                    Some(TotpConfig::decode(t)?)
                };
                SecretMaterial::WebLogin {
                    username,
                    password,
                    totp,
                }
            }
            5 => {
                let client_id = read_secret(&mut r, 3)?;
                let client_secret = read_opt_secret(&mut r, 4)?;
                let refresh_token = read_secret(&mut r, 5)?;
                let access_token = read_opt_secret(&mut r, 6)?;
                let exp = r.field(7)?;
                let access_expires_at_ms = match exp.len() {
                    0 => None,
                    8 => Some(i64::from_be_bytes(
                        <[u8; 8]>::try_from(exp).map_err(|_| CanonError::Length)?,
                    )),
                    _ => return Err(CanonError::Length),
                };
                SecretMaterial::OAuth2Refresh {
                    client_id,
                    client_secret,
                    refresh_token,
                    access_token,
                    access_expires_at_ms,
                }
            }
            6 => {
                let b = r.field(3)?;
                if b.len() > MAX_OPAQUE {
                    return Err(CanonError::Length);
                }
                SecretMaterial::Opaque {
                    bytes: SecretBytes::from(b),
                }
            }
            _ => return Err(CanonError::Value),
        };
        r.finish()?;
        Ok(m)
    }

    /// The values the scrubber must recognise (spec 04 §8.1 last column).
    pub(crate) fn scrub_values(&self) -> Vec<Zeroizing<Vec<u8>>> {
        let z = |b: &[u8]| Zeroizing::new(b.to_vec());
        match self {
            SecretMaterial::BearerToken { token } => vec![z(token.expose().as_bytes())],
            SecretMaterial::ApiKeyHeader { value } => vec![z(value.expose().as_bytes())],
            SecretMaterial::BasicAuth { username, password } => {
                let mut up =
                    Zeroizing::new(Vec::with_capacity(username.len() + 1 + password.len()));
                up.extend_from_slice(username.expose().as_bytes());
                up.push(b':');
                up.extend_from_slice(password.expose().as_bytes());
                vec![z(password.expose().as_bytes()), up]
            }
            SecretMaterial::WebLogin { password, totp, .. } => {
                let mut v = vec![z(password.expose().as_bytes())];
                if let Some(t) = totp {
                    v.push(encode::base32_encode(t.seed.expose()));
                }
                v
            }
            SecretMaterial::OAuth2Refresh {
                client_secret,
                refresh_token,
                access_token,
                ..
            } => {
                let mut v = vec![z(refresh_token.expose().as_bytes())];
                if let Some(a) = access_token {
                    v.push(z(a.expose().as_bytes()));
                }
                if let Some(c) = client_secret {
                    v.push(z(c.expose().as_bytes()));
                }
                v
            }
            SecretMaterial::Opaque { bytes } => vec![z(bytes.expose())],
        }
    }

    /// An owned copy (crate-internal: repin re-encrypts the same material).
    pub(crate) fn duplicate(&self) -> SecretMaterial {
        match self {
            SecretMaterial::BearerToken { token } => SecretMaterial::BearerToken {
                token: token.duplicate(),
            },
            SecretMaterial::ApiKeyHeader { value } => SecretMaterial::ApiKeyHeader {
                value: value.duplicate(),
            },
            SecretMaterial::BasicAuth { username, password } => SecretMaterial::BasicAuth {
                username: username.duplicate(),
                password: password.duplicate(),
            },
            SecretMaterial::WebLogin {
                username,
                password,
                totp,
            } => SecretMaterial::WebLogin {
                username: username.duplicate(),
                password: password.duplicate(),
                totp: totp.as_ref().map(TotpConfig::duplicate),
            },
            SecretMaterial::OAuth2Refresh {
                client_id,
                client_secret,
                refresh_token,
                access_token,
                access_expires_at_ms,
            } => SecretMaterial::OAuth2Refresh {
                client_id: client_id.duplicate(),
                client_secret: client_secret.as_ref().map(SecretString::duplicate),
                refresh_token: refresh_token.duplicate(),
                access_token: access_token.as_ref().map(SecretString::duplicate),
                access_expires_at_ms: *access_expires_at_ms,
            },
            SecretMaterial::Opaque { bytes } => SecretMaterial::Opaque {
                bytes: bytes.duplicate(),
            },
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn totp_cfg() -> TotpConfig {
        TotpConfig {
            seed: SecretBytes::from(&b"12345678901234567890"[..]),
            algorithm: TotpAlgorithm::Sha1,
            digits: 6,
            period_s: 30,
        }
    }

    pub(crate) fn all_materials() -> Vec<(SecretKind, SecretMaterial)> {
        vec![
            (
                SecretKind::BearerToken,
                SecretMaterial::BearerToken {
                    token: "bearer-token-1".into(),
                },
            ),
            (
                SecretKind::ApiKeyHeader {
                    header: HeaderName::parse("x-api-key").unwrap(),
                },
                SecretMaterial::ApiKeyHeader {
                    value: "api-key-value-1".into(),
                },
            ),
            (
                SecretKind::BasicAuth,
                SecretMaterial::BasicAuth {
                    username: "alice".into(),
                    password: "basic-password-1".into(),
                },
            ),
            (
                SecretKind::WebLogin,
                SecretMaterial::WebLogin {
                    username: "bob".into(),
                    password: "web-password-1".into(),
                    totp: Some(totp_cfg()),
                },
            ),
            (
                SecretKind::WebLogin,
                SecretMaterial::WebLogin {
                    username: "bob".into(),
                    password: "web-password-2".into(),
                    totp: None,
                },
            ),
            (
                SecretKind::OAuth2Refresh,
                SecretMaterial::OAuth2Refresh {
                    client_id: "client".into(),
                    client_secret: Some("client-secret-1".into()),
                    refresh_token: "refresh-token-1".into(),
                    access_token: Some("access-token-1".into()),
                    access_expires_at_ms: Some(5_000),
                },
            ),
            (
                SecretKind::OAuth2Refresh,
                SecretMaterial::OAuth2Refresh {
                    client_id: "client".into(),
                    client_secret: None,
                    refresh_token: "refresh-token-2".into(),
                    access_token: None,
                    access_expires_at_ms: None,
                },
            ),
            (
                SecretKind::Opaque,
                SecretMaterial::Opaque {
                    bytes: SecretBytes::from(&b"\x00opaque-bytes\xff"[..]),
                },
            ),
        ]
    }

    #[test]
    fn material_roundtrip_every_kind() {
        for (kind, m) in all_materials() {
            m.validate(&kind).unwrap();
            let enc = m.encode().unwrap();
            let back = SecretMaterial::decode(&enc).unwrap();
            assert_eq!(back.encode().unwrap().as_slice(), enc.as_slice());
            assert_eq!(
                back.duplicate().encode().unwrap().as_slice(),
                enc.as_slice()
            );
            assert_eq!(back.kind_code(), kind.code());
            assert!(format!("{back:?}").ends_with("(<redacted>)"));
            assert!(!m.scrub_values().is_empty());
            assert_eq!(
                SecretKind::from_code(kind.code(), &m.kind_param(&kind))
                    .unwrap()
                    .code(),
                kind.code()
            );
        }
    }

    #[test]
    fn kind_names_and_codes() {
        let names: Vec<_> = (1..=7).map(kind_name).collect();
        assert_eq!(
            names,
            [
                "bearer",
                "api-key",
                "basic",
                "web-login",
                "oauth2",
                "opaque",
                "unknown"
            ]
        );
        assert!(SecretKind::from_code(2, "host").is_none());
        assert!(SecretKind::from_code(9, "").is_none());
        assert_eq!(SecretKind::Opaque.name(), "opaque");
    }

    #[test]
    fn material_validation_and_limits() {
        let m = SecretMaterial::BearerToken { token: "t".into() };
        assert!(m.validate(&SecretKind::BasicAuth).is_err());
        let big = SecretMaterial::Opaque {
            bytes: SecretBytes::from(vec![0u8; MAX_OPAQUE + 1]),
        };
        assert_eq!(
            big.validate(&SecretKind::Opaque),
            Err(TijoriError::Limits(LimitWhat::Material))
        );
        let huge = SecretMaterial::BearerToken {
            token: SecretString::from("x".repeat(MAX_MATERIAL)),
        };
        assert_eq!(
            huge.encode().unwrap_err(),
            TijoriError::Limits(LimitWhat::Material)
        );
        let mut bad = totp_cfg();
        bad.digits = 5;
        assert!(bad.validate().is_err());
        let mut bad = totp_cfg();
        bad.period_s = 301;
        assert!(bad.validate().is_err());
        let mut bad = totp_cfg();
        bad.seed = SecretBytes::from(vec![1u8; 9]);
        assert!(bad.validate().is_err());
        let w = SecretMaterial::WebLogin {
            username: "u".into(),
            password: "p".into(),
            totp: Some(TotpConfig {
                digits: 9,
                ..totp_cfg()
            }),
        };
        assert!(w.validate(&SecretKind::WebLogin).is_err());
        assert!(format!("{:?}", totp_cfg()).contains("redacted"));
    }

    #[test]
    fn material_decode_rejects_garbage() {
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, 9);
        assert!(SecretMaterial::decode(&w.into_vec()).is_err());
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, 1).bytes(3, &[0xff]);
        assert!(SecretMaterial::decode(&w.into_vec()).is_err());
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, 5).str(3, "c").bytes(4, &[0xff]);
        assert!(SecretMaterial::decode(&w.into_vec()).is_err());
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, 5)
            .str(3, "c")
            .bytes(4, b"")
            .str(5, "r")
            .bytes(6, b"")
            .bytes(7, &[1, 2]);
        assert!(SecretMaterial::decode(&w.into_vec()).is_err());
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, 6).bytes(3, &vec![0u8; MAX_OPAQUE + 1]);
        assert!(SecretMaterial::decode(&w.into_vec()).is_err());
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, 4).str(3, "u").str(4, "p").bytes(5, b"junk");
        assert!(SecretMaterial::decode(&w.into_vec()).is_err());
        let mut t = Writer::new("tijori.totp.v1");
        t.u8(2, 7).u8(3, 6).u32(4, 30).bytes(5, b"seed");
        let t = t.into_vec();
        let mut w = Writer::new("tijori.material.v1");
        w.u8(2, 4).str(3, "u").str(4, "p").bytes(5, &t);
        assert!(SecretMaterial::decode(&w.into_vec()).is_err());
    }
}
