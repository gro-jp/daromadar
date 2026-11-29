//! Canonical digest of journal inputs, run inputs and promise settlements (spec 01 §3).
//!
//! `digest(kind, name, value)` is SHA-256 over the magic `b"ZMN1"` followed by three nodes: `kind` and `name` as
//! string nodes, then `value`. Every node is `tag:u8, len:u32 BE, payload` where `len` is the payload length:
//!
//! | value | tag | payload |
//! |---|---|---|
//! | null | `0x00` | empty |
//! | false | `0x01` | empty |
//! | true | `0x02` | empty |
//! | number | `0x03` | `Number::to_string()` bytes |
//! | string | `0x04` | UTF-8 bytes |
//! | array | `0x05` | `count:u32 BE`, then each element node in order |
//! | object | `0x06` | `count:u32 BE`, then per entry a string node (key) and the value node, sorted by key bytes |
//!
//! `serde_json` output is never hashed directly, and hashes are computed from the in-memory value at call time,
//! never from a value read back from JSONB.

use sha2::{Digest as _, Sha256};

/// Magic prefix of every digest.
pub const MAGIC: [u8; 4] = *b"ZMN1";

const TAG_NULL: u8 = 0x00;
const TAG_FALSE: u8 = 0x01;
const TAG_TRUE: u8 = 0x02;
const TAG_NUMBER: u8 = 0x03;
const TAG_STRING: u8 = 0x04;
const TAG_ARRAY: u8 = 0x05;
const TAG_OBJECT: u8 = 0x06;

/// SHA-256 digest of `(kind, name, value)` in the canonical encoding described in the module docs.
#[must_use]
pub fn digest(kind: &str, name: &str, value: &serde_json::Value) -> [u8; 32] {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(&MAGIC);
    push_node(&mut buf, TAG_STRING, kind.as_bytes());
    push_node(&mut buf, TAG_STRING, name.as_bytes());
    encode_value(&mut buf, value);
    Sha256::digest(&buf).into()
}

/// Plain SHA-256, exposed so adapters and the retry jitter share one implementation.
#[must_use]
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Length or count as `u32`. Payloads are bounded by `payload_max_bytes` (≤ 4 GiB by type), so saturation only
/// affects values no store accepts.
fn len_u32(n: usize) -> [u8; 4] {
    u32::try_from(n).unwrap_or(u32::MAX).to_be_bytes()
}

fn push_node(buf: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    buf.push(tag);
    buf.extend_from_slice(&len_u32(payload.len()));
    buf.extend_from_slice(payload);
}

fn encode_value(buf: &mut Vec<u8>, value: &serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Null => push_node(buf, TAG_NULL, &[]),
        Value::Bool(false) => push_node(buf, TAG_FALSE, &[]),
        Value::Bool(true) => push_node(buf, TAG_TRUE, &[]),
        Value::Number(n) => push_node(buf, TAG_NUMBER, n.to_string().as_bytes()),
        Value::String(s) => push_node(buf, TAG_STRING, s.as_bytes()),
        Value::Array(items) => {
            let mut payload = Vec::new();
            payload.extend_from_slice(&len_u32(items.len()));
            for item in items {
                encode_value(&mut payload, item);
            }
            push_node(buf, TAG_ARRAY, &payload);
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            let mut payload = Vec::new();
            payload.extend_from_slice(&len_u32(entries.len()));
            for (k, v) in entries {
                push_node(&mut payload, TAG_STRING, k.as_bytes());
                encode_value(&mut payload, v);
            }
            push_node(buf, TAG_OBJECT, &payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hex(d: &[u8; 32]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn object_key_order_does_not_matter() {
        let a: serde_json::Value =
            serde_json::from_str(r#"{"b":1,"a":[true,null],"c":{"y":2,"x":"s"}}"#).unwrap();
        let b: serde_json::Value =
            serde_json::from_str(r#"{"c":{"x":"s","y":2},"a":[true,null],"b":1}"#).unwrap();
        assert_eq!(digest("step", "n", &a), digest("step", "n", &b));
    }

    #[test]
    fn distinct_encodings() {
        let d = |v: serde_json::Value| digest("step", "n", &v);
        assert_ne!(d(json!("1")), d(json!(1)));
        assert_ne!(d(json!([])), d(json!({})));
        assert_ne!(d(json!(["a", 1])), d(json!({"a": 1})));
        assert_ne!(d(json!(null)), d(json!(false)));
        assert_ne!(d(json!(false)), d(json!(true)));
        assert_ne!(d(json!([[1], 2])), d(json!([[1, 2]])));
        assert_ne!(d(json!(1)), d(json!(1.0)));
        assert_ne!(
            digest("step", "ab", &json!(null)),
            digest("stepa", "b", &json!(null))
        );
        assert_ne!(
            digest("step", "n", &json!(null)),
            digest("step_amo", "n", &json!(null))
        );
    }

    #[test]
    fn golden_vector() {
        // Encoding of ("now", "", null): "ZMN1" 04 00000003 "now" 04 00000000 00 00000000.
        let mut expected = b"ZMN1".to_vec();
        expected.extend_from_slice(&[0x04, 0, 0, 0, 3]);
        expected.extend_from_slice(b"now");
        expected.extend_from_slice(&[0x04, 0, 0, 0, 0, 0x00, 0, 0, 0, 0]);
        assert_eq!(digest("now", "", &json!(null)), sha256(&expected));
        // Pinned (computed with `shasum -a 256`) so that both stores and future refactors agree.
        assert_eq!(
            hex(&digest("now", "", &json!(null))),
            "153b6ef60a09b54cc69125997a416b6465b88a9695325c042fd6216b2db780ea"
        );
    }

    #[test]
    fn nested_object_encoding_is_tlv() {
        // {"a": 1} → 06 len [count=1] [04 00000001 'a'] [03 00000001 '1']
        let mut expected = b"ZMN1".to_vec();
        expected.extend_from_slice(&[0x04, 0, 0, 0, 1, b'k', 0x04, 0, 0, 0, 1, b'n']);
        let payload: Vec<u8> = [
            &[0, 0, 0, 1][..],
            &[0x04, 0, 0, 0, 1, b'a'],
            &[0x03, 0, 0, 0, 1, b'1'],
        ]
        .concat();
        expected.push(0x06);
        expected.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        expected.extend_from_slice(&payload);
        assert_eq!(digest("k", "n", &json!({"a": 1})), sha256(&expected));
    }
}
