//! Trace propagation context: `TraceContext` (spec 00 §2 row 17, spec 08 §12).
//!
//! A [`TraceContext`] is the W3C trace-context triple (trace id, parent span id, sampled flag)
//! handed between crates that may not depend on `daromadar-otel` (MCP server, providers,
//! sandbox). Spec 08 §12.2 fixes `trace_id = run_id` (16 bytes), so one run is one trace.
//! Stored and logged as lowercase hex (spec 13: `^[0-9a-f]{32}$` / `^[0-9a-f]{16}$`).
//!
//! ```
//! use daromadar_types::trace::{SpanId, TraceContext, TraceId};
//! let ctx = TraceContext::new(TraceId::from_bytes([1; 16]), SpanId::from_bytes([2; 8]), true);
//! let header = ctx.to_traceparent();
//! assert_eq!(header, "00-01010101010101010101010101010101-0202020202020202-01");
//! assert_eq!(TraceContext::parse_traceparent(&header).unwrap(), ctx);
//! ```

use crate::hex;
use std::fmt;
use std::str::FromStr;

/// A text that is not a valid trace id, span id or `traceparent` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid trace context: expected lowercase hex ids that are not all zero")]
pub struct ParseTraceError;

macro_rules! hex_id {
    ($(#[$meta:meta])* $name:ident, $len:literal) => {
        $(#[$meta])*
        #[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name([u8; $len]);

        impl $name {
            /// Wraps raw bytes.
            pub const fn from_bytes(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }

            /// The raw bytes.
            pub const fn to_bytes(self) -> [u8; $len] {
                self.0
            }

            /// `false` for the all-zero id, which W3C trace context treats as invalid.
            pub fn is_valid(&self) -> bool {
                self.0.iter().any(|b| *b != 0)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&hex::encode(&self.0))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self)
            }
        }

        impl FromStr for $name {
            type Err = ParseTraceError;

            /// Strict: exactly the lowercase hex form, not all zero.
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                hex::decode_lower::<$len>(s)
                    .map(Self)
                    .filter(Self::is_valid)
                    .ok_or(ParseTraceError)
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&hex::encode(&self.0))
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = <std::borrow::Cow<'de, str> as serde::Deserialize>::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

hex_id!(
    /// A 16-byte W3C trace id (32 lowercase hex digits).
    TraceId,
    16
);
hex_id!(
    /// An 8-byte W3C span id (16 lowercase hex digits).
    SpanId,
    8
);

impl TraceId {
    /// The trace id of a run: the run id's 16 bytes (spec 08 §12.2).
    pub const fn from_uuid(uuid: uuid::Uuid) -> Self {
        Self(uuid.into_bytes())
    }
}

/// The W3C trace-context triple: which trace, which parent span, and whether it is sampled.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TraceContext {
    /// The trace (for daromadar: the run id's bytes).
    pub trace_id: TraceId,
    /// The parent span.
    pub span_id: SpanId,
    /// The W3C `sampled` flag.
    pub sampled: bool,
}

impl TraceContext {
    /// A context from its parts.
    pub const fn new(trace_id: TraceId, span_id: SpanId, sampled: bool) -> Self {
        Self {
            trace_id,
            span_id,
            sampled,
        }
    }

    /// `true` when both ids are non-zero.
    pub fn is_valid(&self) -> bool {
        self.trace_id.is_valid() && self.span_id.is_valid()
    }

    /// The W3C `traceparent` header value: `00-<trace id>-<span id>-<flags>`.
    pub fn to_traceparent(&self) -> String {
        let flags = if self.sampled { "01" } else { "00" };
        format!("00-{}-{}-{flags}", self.trace_id, self.span_id)
    }

    /// Parses a version-`00` `traceparent` value (strict lowercase hex, non-zero ids).
    pub fn parse_traceparent(text: &str) -> Result<Self, ParseTraceError> {
        let mut parts = text.split('-');
        let (Some("00"), Some(trace), Some(span), Some(flags), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(ParseTraceError);
        };
        let [flags] = hex::decode_lower::<1>(flags).ok_or(ParseTraceError)?;
        Ok(Self {
            trace_id: trace.parse()?,
            span_id: span.parse()?,
            sampled: flags & 0x01 == 0x01,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(sampled: bool) -> TraceContext {
        TraceContext::new(
            TraceId::from_bytes([0xab; 16]),
            SpanId::from_bytes([0x0c; 8]),
            sampled,
        )
    }

    #[test]
    fn hex_forms() {
        let t = TraceId::from_bytes([0xab; 16]);
        assert_eq!(t.to_string(), "ab".repeat(16));
        assert_eq!(format!("{t:?}"), format!("TraceId({})", "ab".repeat(16)));
        assert_eq!("ab".repeat(16).parse::<TraceId>().unwrap(), t);
        assert_eq!(t.to_bytes(), [0xab; 16]);
        assert_eq!(
            "0c".repeat(8).parse::<SpanId>().unwrap().to_bytes(),
            [0x0c; 8]
        );
        assert_eq!("AB".repeat(16).parse::<TraceId>(), Err(ParseTraceError));
        assert_eq!("00".repeat(16).parse::<TraceId>(), Err(ParseTraceError));
        assert_eq!("ab".parse::<SpanId>(), Err(ParseTraceError));
    }

    #[test]
    fn trace_id_of_run() {
        let uuid = uuid::Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
        assert_eq!(
            TraceId::from_uuid(uuid).to_string(),
            "0102030405060708090a0b0c0d0e0f10"
        );
    }

    #[test]
    fn traceparent_round_trip() {
        for sampled in [true, false] {
            let c = ctx(sampled);
            assert!(c.is_valid());
            assert_eq!(
                TraceContext::parse_traceparent(&c.to_traceparent()).unwrap(),
                c
            );
        }
        let header = format!("00-{}-{}-03", "ab".repeat(16), "0c".repeat(8));
        assert!(TraceContext::parse_traceparent(&header).unwrap().sampled);
    }

    #[test]
    fn traceparent_rejects_malformed() {
        let t = "ab".repeat(16);
        let s = "0c".repeat(8);
        for bad in [
            String::new(),
            format!("01-{t}-{s}-01"),
            format!("00-{t}-{s}"),
            format!("00-{t}-{s}-01-extra"),
            format!("00-{t}-{s}-1"),
            format!("00-{t}-{s}-0G"),
            format!("00-{}-{s}-01", "0".repeat(32)),
            format!("00-{t}-{}-01", "0".repeat(16)),
            format!("00-{}-{s}-01", t.to_uppercase()),
        ] {
            assert_eq!(
                TraceContext::parse_traceparent(&bad),
                Err(ParseTraceError),
                "{bad}"
            );
        }
        let invalid = TraceContext::new(
            TraceId::from_bytes([0; 16]),
            SpanId::from_bytes([1; 8]),
            true,
        );
        assert!(!invalid.is_valid());
        assert!(ParseTraceError.to_string().contains("lowercase hex"));
    }

    #[test]
    fn serde_as_hex_fields() {
        let c = ctx(true);
        let json = serde_json::to_value(c).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"trace_id": "ab".repeat(16), "span_id": "0c".repeat(8), "sampled": true})
        );
        assert_eq!(serde_json::from_value::<TraceContext>(json).unwrap(), c);
        assert!(serde_json::from_str::<SpanId>("\"zz\"").is_err());
    }
}
