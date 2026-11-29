//! Value parsers shared by configuration loading (spec 00 §2 row 17, spec 10 §9.2).
//!
//! One value rule for every config file (`daromadar.toml`, `routing.toml`, `policy.toml`):
//!
//! - **durations** are strings: a whole number followed by `ms`, `s`, `m`, `h` or `d`
//!   (`"250ms"`, `"30s"`, `"30m"`, `"12h"`, `"7d"`). The bare string `"0"` is also accepted and
//!   means zero; a key whose owning spec does not allow zero rejects it with
//!   [`DurationMs::is_zero`]. A bare number (`lock_wait = 10000`), a number string without a
//!   unit (`"30"`), spaces (`"30 min"`) or fractions (`"1.5h"`) are errors.
//! - **sizes** are strings: a whole number followed by `B`, `KiB`, `MiB` or `GiB` (binary units
//!   only; `"800KB"` and `"10MB"` are errors, so an exact decimal count is written in `B`).
//! - key names carry no unit suffix (no `_ms`, `_s`, `_bytes`): the unit is in the value.
//!
//! ```
//! use daromadar_types::config::{ByteSize, DurationMs};
//! #[derive(serde::Deserialize)]
//! struct Daemon { shutdown_grace: DurationMs, max_size: ByteSize }
//! let cfg: Daemon = serde_json::from_str(r#"{"shutdown_grace": "30s", "max_size": "800KiB"}"#)?;
//! assert_eq!(cfg.shutdown_grace.as_ms(), 30_000);
//! assert_eq!(cfg.max_size.bytes(), 819_200);
//! assert_eq!("30m".parse::<DurationMs>()?, "1800s".parse::<DurationMs>()?);
//! assert!("30".parse::<DurationMs>().is_err());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::fmt;
use std::str::FromStr;

/// A config value that does not follow the value rule. The message names the kind of value and
/// says what is expected; it never echoes the rejected input (spec 00 §11.3), because a value
/// pasted into the wrong key may be a secret.
///
/// A future config loader (spec 10 §9.2) must keep the same rule for its own errors: report the
/// key path plus line and column, not the `toml` crate's source snippet, since that snippet quotes
/// the offending line and so the value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigValueError {
    /// Not a duration string.
    #[error(
        "invalid duration: write a whole number followed by ms, s, m, h or d \
         (for example \"30s\" or \"12h\")"
    )]
    Duration,
    /// Not a size string.
    #[error(
        "invalid size: write a whole number followed by B, KiB, MiB or GiB \
         (for example \"800KiB\" or \"4MiB\")"
    )]
    Size,
    /// The number does not fit in 64 bits after applying the unit.
    #[error("{kind} is too large")]
    Overflow {
        /// `"duration"` or `"size"`.
        kind: &'static str,
    },
}

/// Splits `"<digits><unit>"`; `None` if there are no leading digits.
fn split_number(text: &str) -> Option<(&str, &str)> {
    let end = text
        .bytes()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(text.len());
    (end > 0).then(|| text.split_at(end))
}

/// A duration from a config file, in milliseconds.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DurationMs(u64);

const DURATION_UNITS: [(&str, u64); 5] = [
    ("d", 86_400_000),
    ("h", 3_600_000),
    ("m", 60_000),
    ("s", 1_000),
    ("ms", 1),
];

impl DurationMs {
    /// Zero.
    pub const ZERO: DurationMs = DurationMs(0);

    /// A duration of `ms` milliseconds.
    pub const fn from_ms(ms: u64) -> Self {
        Self(ms)
    }

    /// The duration in milliseconds.
    pub const fn as_ms(self) -> u64 {
        self.0
    }

    /// `true` for zero (`"0"`, `"0s"`, …), which several keys use to mean "off".
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// As a `std::time::Duration`.
    pub const fn to_std(self) -> std::time::Duration {
        std::time::Duration::from_millis(self.0)
    }
}

/// Parses a duration string into milliseconds (see the [module docs](self)).
pub fn parse_duration_ms(text: &str) -> Result<u64, ConfigValueError> {
    if text == "0" {
        return Ok(0);
    }
    let bad = || ConfigValueError::Duration;
    let (digits, unit) = split_number(text).ok_or_else(bad)?;
    let factor = DURATION_UNITS
        .iter()
        .find(|(name, _)| *name == unit)
        .map(|(_, f)| *f)
        .ok_or_else(bad)?;
    let overflow = || ConfigValueError::Overflow { kind: "duration" };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(overflow)
}

impl FromStr for DurationMs {
    type Err = ConfigValueError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_duration_ms(s).map(Self)
    }
}

impl fmt::Display for DurationMs {
    /// The largest unit that divides the value exactly (`"90s"`, `"2h"`); zero is `"0"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 {
            return f.write_str("0");
        }
        let (unit, factor) = DURATION_UNITS
            .iter()
            .find(|(_, factor)| self.0.is_multiple_of(*factor))
            .copied()
            .unwrap_or(("ms", 1));
        write!(f, "{}{unit}", self.0 / factor)
    }
}

/// A byte size from a config file.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteSize(u64);

const SIZE_UNITS: [(&str, u64); 4] = [
    ("GiB", 1 << 30),
    ("MiB", 1 << 20),
    ("KiB", 1 << 10),
    ("B", 1),
];

impl ByteSize {
    /// A size of `bytes` bytes.
    pub const fn from_bytes(bytes: u64) -> Self {
        Self(bytes)
    }

    /// The size in bytes.
    pub const fn bytes(self) -> u64 {
        self.0
    }
}

/// Parses a size string into bytes (see the [module docs](self)).
pub fn parse_size_bytes(text: &str) -> Result<u64, ConfigValueError> {
    let bad = || ConfigValueError::Size;
    let (digits, unit) = split_number(text).ok_or_else(bad)?;
    let factor = SIZE_UNITS
        .iter()
        .find(|(name, _)| *name == unit)
        .map(|(_, f)| *f)
        .ok_or_else(bad)?;
    let overflow = || ConfigValueError::Overflow { kind: "size" };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(overflow)
}

impl FromStr for ByteSize {
    type Err = ConfigValueError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_size_bytes(s).map(Self)
    }
}

impl fmt::Display for ByteSize {
    /// The largest binary unit that divides the value exactly (`"800KiB"`); zero is `"0B"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (unit, factor) = SIZE_UNITS
            .iter()
            .find(|(_, factor)| self.0 != 0 && self.0.is_multiple_of(*factor))
            .copied()
            .unwrap_or(("B", 1));
        write!(f, "{}{unit}", self.0 / factor)
    }
}

/// Serde visitor that accepts only strings, so a bare TOML/JSON number gets a clear error.
struct StrVisitor<T> {
    expecting: &'static str,
    _marker: std::marker::PhantomData<T>,
}

impl<T> serde::de::Visitor<'_> for StrVisitor<T>
where
    T: FromStr<Err = ConfigValueError>,
{
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.expecting)
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<T, E> {
        v.parse().map_err(E::custom)
    }
}

macro_rules! serde_as_string {
    ($name:ident, $expecting:literal) => {
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                deserializer.deserialize_str(StrVisitor {
                    expecting: $expecting,
                    _marker: std::marker::PhantomData,
                })
            }
        }
    };
}

serde_as_string!(
    DurationMs,
    "a duration string such as \"30s\" (units ms, s, m, h, d)"
);
serde_as_string!(
    ByteSize,
    "a size string such as \"800KiB\" (units B, KiB, MiB, GiB)"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        for (text, ms) in [
            ("0", 0),
            ("0s", 0),
            ("250ms", 250),
            ("30s", 30_000),
            ("30m", 1_800_000),
            ("1800s", 1_800_000),
            ("12h", 43_200_000),
            ("7d", 604_800_000),
            ("007s", 7_000),
        ] {
            assert_eq!(text.parse::<DurationMs>().unwrap().as_ms(), ms, "{text}");
        }
        assert_eq!(
            "30m".parse::<DurationMs>().unwrap(),
            "1800s".parse::<DurationMs>().unwrap()
        );
    }

    #[test]
    fn duration_errors() {
        for bad in [
            "", "30", "30 min", "30 s", " 30s", "30s ", "1.5h", "-1s", "+1s", "s", "30S", "30sec",
            "00", "1w",
        ] {
            assert_eq!(
                parse_duration_ms(bad),
                Err(ConfigValueError::Duration),
                "{bad:?}"
            );
        }
        assert!(matches!(
            parse_duration_ms("99999999999999999999ms"),
            Err(ConfigValueError::Overflow {
                kind: "duration",
                ..
            })
        ));
        assert!(matches!(
            parse_duration_ms("18446744073709551615d"),
            Err(ConfigValueError::Overflow { .. })
        ));
        let long = format!("{}x", "1".repeat(100));
        assert_eq!(parse_duration_ms(&long), Err(ConfigValueError::Duration));
        let msg = ConfigValueError::Duration.to_string();
        assert!(msg.starts_with("invalid duration:") && msg.contains("ms, s, m, h or d"));
    }

    #[test]
    fn duration_display_and_helpers() {
        for (ms, text) in [
            (0, "0"),
            (1, "1ms"),
            (1_500, "1500ms"),
            (90_000, "90s"),
            (7_200_000, "2h"),
            (86_400_000, "1d"),
        ] {
            let d = DurationMs::from_ms(ms);
            assert_eq!(d.to_string(), text);
            assert_eq!(text.parse::<DurationMs>().unwrap(), d);
        }
        assert!(DurationMs::ZERO.is_zero());
        assert!(!DurationMs::from_ms(1).is_zero());
        assert_eq!(
            DurationMs::from_ms(1_500).to_std(),
            std::time::Duration::from_millis(1_500)
        );
    }

    #[test]
    fn sizes() {
        for (text, bytes) in [
            ("0B", 0),
            ("800000B", 800_000),
            ("800KiB", 819_200),
            ("4MiB", 4 << 20),
            ("1GiB", 1 << 30),
        ] {
            assert_eq!(text.parse::<ByteSize>().unwrap().bytes(), bytes, "{text}");
        }
        for bad in [
            "", "0", "800KB", "10MB", "1 KiB", "1kib", "1.5MiB", "KiB", "1TiB",
        ] {
            assert_eq!(
                parse_size_bytes(bad),
                Err(ConfigValueError::Size),
                "{bad:?}"
            );
        }
        assert!(matches!(
            parse_size_bytes("17179869184GiB"),
            Err(ConfigValueError::Overflow { kind: "size", .. })
        ));
        assert_eq!(
            ConfigValueError::Overflow { kind: "size" }.to_string(),
            "size is too large"
        );
        assert!(ConfigValueError::Size.to_string().contains("KiB"));
    }

    #[test]
    fn size_display() {
        for (bytes, text) in [
            (0, "0B"),
            (5, "5B"),
            (819_200, "800KiB"),
            (4 << 20, "4MiB"),
            (3 << 30, "3GiB"),
            (1_025, "1025B"),
        ] {
            let s = ByteSize::from_bytes(bytes);
            assert_eq!(s.to_string(), text);
            assert_eq!(text.parse::<ByteSize>().unwrap(), s);
        }
    }

    #[test]
    fn serde_strings_only() {
        #[derive(serde::Deserialize, serde::Serialize, Debug, PartialEq)]
        struct Cfg {
            wait: DurationMs,
            size: ByteSize,
        }
        let cfg: Cfg = serde_json::from_str(r#"{"wait":"20s","size":"4MiB"}"#).unwrap();
        assert_eq!(
            cfg,
            Cfg {
                wait: DurationMs::from_ms(20_000),
                size: ByteSize::from_bytes(4 << 20)
            }
        );
        assert_eq!(
            serde_json::to_string(&cfg).unwrap(),
            r#"{"wait":"20s","size":"4MiB"}"#
        );
        let err = serde_json::from_str::<Cfg>(r#"{"wait":10000,"size":"1B"}"#).unwrap_err();
        assert!(err.to_string().contains("a duration string"), "{err}");
        let err = serde_json::from_str::<Cfg>(r#"{"wait":"1s","size":5}"#).unwrap_err();
        assert!(err.to_string().contains("a size string"), "{err}");
        let err = serde_json::from_str::<Cfg>(r#"{"wait":"30","size":"1B"}"#).unwrap_err();
        assert!(err.to_string().contains("invalid duration"), "{err}");
    }

    /// A value that looks like a secret, pasted into the wrong key.
    const MARKER: &str = "sk-ant-SECRETSECRET";

    fn assert_no_echo(what: &str, err: &dyn std::fmt::Debug, display: &str) {
        assert!(
            !display.contains(MARKER),
            "{what}: Display echoes input: {display}"
        );
        let debug = format!("{err:?}");
        assert!(
            !debug.contains(MARKER),
            "{what}: Debug echoes input: {debug}"
        );
        assert!(
            !display.contains("SECRET") && !debug.contains("SECRET"),
            "{what}"
        );
    }

    #[test]
    fn errors_never_echo_the_rejected_input() {
        let cases = [
            ("duration", format!("30{MARKER}"), true),
            ("duration", format!("{MARKER}30s"), true),
            (
                "duration overflow",
                "99999999999999999999d".to_owned(),
                true,
            ),
            ("size", format!("1{MARKER}"), false),
            ("size", format!("{MARKER}1KiB"), false),
            ("size overflow", "99999999999999999999GiB".to_owned(), false),
        ];
        for (what, text, is_duration) in cases {
            if is_duration {
                let err = text.parse::<DurationMs>().unwrap_err();
                assert_no_echo(what, &err, &err.to_string());
                assert!(!err.to_string().contains("99999"), "{what}: {err}");
            } else {
                let err = text.parse::<ByteSize>().unwrap_err();
                assert_no_echo(what, &err, &err.to_string());
                assert!(!err.to_string().contains("99999"), "{what}: {err}");
            }
        }
        // the overflow variants still name the kind
        assert_eq!(
            "99999999999999999999d"
                .parse::<DurationMs>()
                .unwrap_err()
                .to_string(),
            "duration is too large"
        );
        assert_eq!(
            "99999999999999999999GiB"
                .parse::<ByteSize>()
                .unwrap_err()
                .to_string(),
            "size is too large"
        );
    }

    #[test]
    fn serde_errors_never_echo_the_rejected_input() {
        use std::collections::BTreeMap;
        for value in [format!("30{MARKER}"), MARKER.to_owned()] {
            let doc = format!(r#"{{"wait":"{value}"}}"#);
            let err = serde_json::from_str::<BTreeMap<String, DurationMs>>(&doc).unwrap_err();
            assert_no_echo("serde duration", &err, &err.to_string());
            assert!(err.to_string().starts_with("invalid duration:"), "{err}");

            let doc = format!(r#"{{"size":"{value}"}}"#);
            let err = serde_json::from_str::<BTreeMap<String, ByteSize>>(&doc).unwrap_err();
            assert_no_echo("serde size", &err, &err.to_string());
            assert!(err.to_string().starts_with("invalid size:"), "{err}");
        }
    }
}
