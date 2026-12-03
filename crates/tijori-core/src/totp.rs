//! RFC 6238 TOTP (spec 04 §13), own implementation over RustCrypto HMAC (no `totp-rs`). Codes are computed only
//! inside `TotpSink` deliveries; the seed never leaves the vault.

use hmac::{Hmac, KeyInit, Mac};
use zeroize::Zeroizing;

pub use crate::encode::base32_decode;
use crate::error::TijoriError;
use crate::material::{TotpAlgorithm, TotpConfig};
use crate::secret::{SecretBytes, SecretString};

/// One TOTP code.
#[derive(Debug)]
pub struct TotpCode {
    /// The zero-padded code.
    pub code: SecretString,
    /// The time step it belongs to.
    pub step: u64,
    /// End of its validity (epoch ms).
    pub valid_until_ms: i64,
}

fn mac_digest<M: Mac + KeyInit>(
    seed: &[u8],
    msg: &[u8],
) -> Result<Zeroizing<Vec<u8>>, TijoriError> {
    let mut m =
        <M as KeyInit>::new_from_slice(seed).map_err(|_| TijoriError::InvalidInput("totp seed"))?;
    m.update(msg);
    Ok(Zeroizing::new(m.finalize().into_bytes().to_vec()))
}

/// The code at `now_ms` (T0 = 0).
///
/// # Errors
///
/// [`TijoriError::InvalidInput`] for digits outside 6..=8, a period outside 1..=300 s, a seed outside 10..=128
/// bytes, or a negative time.
pub fn totp_at(cfg: &TotpConfig, now_ms: i64) -> Result<TotpCode, TijoriError> {
    cfg.validate()?;
    let now_s = u64::try_from(now_ms).map_err(|_| TijoriError::InvalidInput("totp time"))? / 1000;
    let period = u64::from(cfg.period_s);
    let step = now_s / period;
    let msg = step.to_be_bytes();
    let seed = cfg.seed.expose();
    let digest = match cfg.algorithm {
        TotpAlgorithm::Sha1 => mac_digest::<Hmac<sha1::Sha1>>(seed, &msg)?,
        TotpAlgorithm::Sha256 => mac_digest::<Hmac<sha2::Sha256>>(seed, &msg)?,
        TotpAlgorithm::Sha512 => mac_digest::<Hmac<sha2::Sha512>>(seed, &msg)?,
    };
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let bin = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    let modulus = 10u32.pow(u32::from(cfg.digits));
    let value = bin % modulus;
    let code = SecretString::new(format!("{value:0width$}", width = usize::from(cfg.digits)));
    let valid_until_s = (step + 1).saturating_mul(period);
    let valid_until_ms = i64::try_from(valid_until_s.saturating_mul(1000)).unwrap_or(i64::MAX);
    Ok(TotpCode {
        code,
        step,
        valid_until_ms,
    })
}

/// Parses `otpauth://totp/<label>?secret=&algorithm=&digits=&period=` (defaults SHA1, 6 digits, 30 s).
///
/// # Errors
///
/// [`TijoriError::Unsupported`] for `otpauth://hotp`; [`TijoriError::InvalidInput`] for any other malformed URI.
pub fn parse_otpauth(uri: &str) -> Result<TotpConfig, TijoriError> {
    let url = url::Url::parse(uri).map_err(|_| TijoriError::InvalidInput("otpauth uri"))?;
    if url.scheme() != "otpauth" {
        return Err(TijoriError::InvalidInput("otpauth scheme"));
    }
    match url.host_str() {
        Some("totp") => {}
        Some("hotp") => return Err(TijoriError::Unsupported("hotp")),
        _ => return Err(TijoriError::InvalidInput("otpauth type")),
    }
    let mut seed: Option<SecretBytes> = None;
    let mut algorithm = TotpAlgorithm::Sha1;
    let mut digits = 6u8;
    let mut period_s = 30u32;
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "secret" => {
                let v = Zeroizing::new(v.into_owned());
                seed = Some(base32_decode(&v)?);
            }
            "algorithm" => {
                algorithm = match v.to_ascii_uppercase().as_str() {
                    "SHA1" => TotpAlgorithm::Sha1,
                    "SHA256" => TotpAlgorithm::Sha256,
                    "SHA512" => TotpAlgorithm::Sha512,
                    _ => return Err(TijoriError::InvalidInput("otpauth algorithm")),
                }
            }
            "digits" => {
                digits = v
                    .parse()
                    .map_err(|_| TijoriError::InvalidInput("otpauth digits"))?
            }
            "period" => {
                period_s = v
                    .parse()
                    .map_err(|_| TijoriError::InvalidInput("otpauth period"))?
            }
            _ => {}
        }
    }
    let cfg = TotpConfig {
        seed: seed.ok_or(TijoriError::InvalidInput("otpauth secret"))?,
        algorithm,
        digits,
        period_s,
    };
    cfg.validate()?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(seed: &[u8], algorithm: TotpAlgorithm, digits: u8) -> TotpConfig {
        TotpConfig {
            seed: SecretBytes::from(seed),
            algorithm,
            digits,
            period_s: 30,
        }
    }

    #[test]
    fn totp_rfc6238_vectors() {
        let s1 = b"12345678901234567890";
        let s256 = b"12345678901234567890123456789012";
        let s512 = b"1234567890123456789012345678901234567890123456789012345678901234";
        let rows: [(i64, u64, &str, &str, &str); 6] = [
            (59, 1, "94287082", "46119246", "90693936"),
            (
                1_111_111_109,
                37_037_036,
                "07081804",
                "68084774",
                "25091201",
            ),
            (
                1_111_111_111,
                37_037_037,
                "14050471",
                "67062674",
                "99943326",
            ),
            (
                1_234_567_890,
                41_152_263,
                "89005924",
                "91819424",
                "93441116",
            ),
            (
                2_000_000_000,
                66_666_666,
                "69279037",
                "90698825",
                "38618901",
            ),
            (
                20_000_000_000,
                666_666_666,
                "65353130",
                "77737706",
                "47863826",
            ),
        ];
        let mut n = 0;
        for (t, step, c1, c256, c512) in rows {
            for (seed, alg, want) in [
                (&s1[..], TotpAlgorithm::Sha1, c1),
                (&s256[..], TotpAlgorithm::Sha256, c256),
                (&s512[..], TotpAlgorithm::Sha512, c512),
            ] {
                let c = totp_at(&cfg(seed, alg, 8), t * 1000).unwrap();
                assert_eq!(c.code.expose(), want, "t={t} {alg:?}");
                assert_eq!(c.step, step);
                assert_eq!(
                    c.valid_until_ms,
                    i64::try_from((step + 1) * 30 * 1000).unwrap()
                );
                n += 1;
            }
        }
        assert_eq!(n, 18);
    }

    #[test]
    fn totp_six_digits() {
        let c = totp_at(
            &cfg(b"12345678901234567890", TotpAlgorithm::Sha1, 6),
            59_000,
        )
        .unwrap();
        assert_eq!(c.code.expose(), "287082");
        assert!(totp_at(&cfg(b"12345678901234567890", TotpAlgorithm::Sha1, 6), -1).is_err());
        assert!(totp_at(&cfg(b"12345678901234567890", TotpAlgorithm::Sha1, 9), 0).is_err());
    }

    #[test]
    fn otpauth_parse_cases() {
        let c = parse_otpauth(
            "otpauth://totp/Example:alice?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Example",
        )
        .unwrap();
        assert_eq!(c.seed.expose(), b"12345678901234567890");
        assert_eq!(
            (c.algorithm, c.digits, c.period_s),
            (TotpAlgorithm::Sha1, 6, 30)
        );
        let c = parse_otpauth(
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&algorithm=sha256&digits=8&period=60",
        )
        .unwrap();
        assert_eq!(
            (c.algorithm, c.digits, c.period_s),
            (TotpAlgorithm::Sha256, 8, 60)
        );
        let c = parse_otpauth(
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&algorithm=SHA512",
        )
        .unwrap();
        assert_eq!(c.algorithm, TotpAlgorithm::Sha512);
        for bad in [
            "not a uri",
            "https://totp/x?secret=GEZDGNBVGY3TQOJQ",
            "otpauth://other/x?secret=GEZDGNBVGY3TQOJQ",
            "otpauth://totp/x",
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ&algorithm=md5",
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ&digits=x",
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ&period=x",
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ&digits=10",
            "otpauth://totp/x?secret=GE",
            "otpauth://totp/x?secret=1",
        ] {
            assert!(
                matches!(parse_otpauth(bad), Err(TijoriError::InvalidInput(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn totp_rejects_hotp() {
        assert_eq!(
            parse_otpauth("otpauth://hotp/x?secret=GEZDGNBVGY3TQOJQ&counter=1").unwrap_err(),
            TijoriError::Unsupported("hotp")
        );
    }
}
