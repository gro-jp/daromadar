//! Trace propagation context: `TraceContext` (spec 00 §2 row 17, spec 08 §12).
//!
//! A [`TraceContext`] is the W3C trace-context triple (trace id, parent span id, sampled flag)
//! handed between crates that may not depend on `daromadar-otel` (MCP server, providers,
//! sandbox). Spec 08 §12.2 fixes `trace_id = run_id` (16 bytes), so one run is one trace.
//! Stored and logged as lowercase hex (spec 13: `^[0-9a-f]{32}$` / `^[0-9a-f]{16}$`).
//!
//! W3C trace context treats an all-zero trace id or span id as invalid, so [`TraceId`] and
//! [`SpanId`] cannot hold one: their constructors reject it, exactly as parsing and
//! deserialization do. Every value that exists therefore serializes to a form that parses back.
//!
//! ```
//! use daromadar_types::trace::{ParseTraceError, SpanId, TraceContext, TraceId};
//! let ctx = TraceContext::new(TraceId::try_from([1; 16])?, SpanId::try_from([2; 8])?, true);
//! let header = ctx.to_traceparent();
//! assert_eq!(header, "00-01010101010101010101010101010101-0202020202020202-01");
//! assert_eq!(TraceContext::parse_traceparent(&header)?, ctx);
//! assert_eq!(TraceId::try_from([0; 16]), Err(ParseTraceError));
//! # Ok::<(), ParseTraceError>(())
//! ```

use crate::hex;
use std::fmt;
use std::str::FromStr;

/// A text or byte array that is not a valid trace id, span id or `traceparent` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid trace context: expected lowercase hex ids that are not all zero")]
pub struct ParseTraceError;

/// `true` when some byte is non-zero (W3C: an all-zero id is invalid).
const fn any_non_zero(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0 {
            return true;
        }
        i += 1;
    }
    false
}

macro_rules! hex_id {
    ($(#[$meta:meta])* $name:ident, $len:literal) => {
        $(#[$meta])*
        ///
        /// Never all zero: [`Self::from_bytes`], [`TryFrom`], [`FromStr`] and deserialization all
        /// reject the all-zero id.
        #[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name([u8; $len]);

        impl $name {
            /// Wraps raw bytes; `None` for the all-zero id, which W3C trace context treats as
            /// invalid.
            pub const fn from_bytes(bytes: [u8; $len]) -> Option<Self> {
                if any_non_zero(&bytes) {
                    Some(Self(bytes))
                } else {
                    None
                }
            }

            /// The raw bytes (never all zero).
            pub const fn to_bytes(self) -> [u8; $len] {
                self.0
            }
        }

        impl TryFrom<[u8; $len]> for $name {
            type Error = ParseTraceError;

            /// Like [`Self::from_bytes`], with an error for the all-zero id.
            fn try_from(bytes: [u8; $len]) -> Result<Self, Self::Error> {
                Self::from_bytes(bytes).ok_or(ParseTraceError)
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
                    .and_then(Self::from_bytes)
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
    /// The trace id of a run: the run id's 16 bytes (spec 08 §12.2); `None` for the nil UUID,
    /// whose bytes are all zero.
    pub const fn from_uuid(uuid: uuid::Uuid) -> Option<Self> {
        Self::from_bytes(uuid.into_bytes())
    }
}

/// The W3C trace-context triple: which trace, which parent span, and whether it is sampled.
///
/// Always valid: its ids cannot be all zero, so it serializes, deserializes and goes through
/// `traceparent` without loss.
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
    use proptest::prelude::*;

    fn ctx(sampled: bool) -> TraceContext {
        TraceContext::new(
            TraceId::try_from([0xab; 16]).unwrap(),
            SpanId::try_from([0x0c; 8]).unwrap(),
            sampled,
        )
    }

    #[test]
    fn hex_forms() {
        let t = TraceId::try_from([0xab; 16]).unwrap();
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

    /// An all-zero id serialized fine but failed to deserialize; now it cannot be built at all.
    #[test]
    fn zero_ids_are_rejected_at_construction() {
        assert_eq!(TraceId::from_bytes([0; 16]), None);
        assert_eq!(SpanId::from_bytes([0; 8]), None);
        assert_eq!(TraceId::try_from([0; 16]), Err(ParseTraceError));
        assert_eq!(SpanId::try_from([0; 8]), Err(ParseTraceError));
        assert_eq!(TraceId::from_uuid(uuid::Uuid::nil()), None);
        // One non-zero byte anywhere is enough.
        let mut last = [0; 16];
        last[15] = 1;
        assert_eq!(TraceId::from_bytes(last).map(TraceId::to_bytes), Some(last));
        assert!(SpanId::from_bytes([0, 0, 0, 0, 0, 0, 0, 1]).is_some());
        // The serde form of an all-zero id is refused too.
        let zeros = serde_json::json!({"trace_id": "0".repeat(32), "span_id": "0c".repeat(8), "sampled": true});
        assert!(serde_json::from_value::<TraceContext>(zeros).is_err());
        let zeros = serde_json::json!({"trace_id": "ab".repeat(16), "span_id": "0".repeat(16), "sampled": true});
        assert!(serde_json::from_value::<TraceContext>(zeros).is_err());
    }

    #[test]
    fn trace_id_of_run() {
        let uuid = uuid::Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
        assert_eq!(
            TraceId::from_uuid(uuid).unwrap().to_string(),
            "0102030405060708090a0b0c0d0e0f10"
        );
    }

    #[test]
    fn traceparent_round_trip() {
        for sampled in [true, false] {
            let c = ctx(sampled);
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

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]
        /// Construction and parsing agree, and every context that can be built round-trips
        /// through serde_json and `traceparent`. Zero ids are drawn often enough to be covered.
        #[test]
        fn every_constructible_context_round_trips(
            trace in prop_oneof![Just([0u8; 16]), any::<[u8; 16]>()],
            span in prop_oneof![Just([0u8; 8]), any::<[u8; 8]>()],
            sampled in any::<bool>(),
        ) {
            let trace_id = TraceId::from_bytes(trace);
            let span_id = SpanId::from_bytes(span);
            prop_assert_eq!(trace_id.is_some(), trace.iter().any(|b| *b != 0));
            prop_assert_eq!(span_id.is_some(), span.iter().any(|b| *b != 0));
            prop_assert_eq!(hex::encode(&trace).parse::<TraceId>().ok(), trace_id);
            prop_assert_eq!(hex::encode(&span).parse::<SpanId>().ok(), span_id);
            if let (Some(trace_id), Some(span_id)) = (trace_id, span_id) {
                let c = TraceContext::new(trace_id, span_id, sampled);
                let json = serde_json::to_string(&c).unwrap();
                prop_assert_eq!(serde_json::from_str::<TraceContext>(&json).unwrap(), c);
                prop_assert_eq!(TraceContext::parse_traceparent(&c.to_traceparent()).unwrap(), c);
            }
        }
    }
}
