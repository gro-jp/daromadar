//! Payload rules of spec 08 §3.3 that apply to any payload JSON, whatever its event type.
//!
//! [`crate::AuditEvent::payload_json`] runs them in this order: [`normalise`] (rule 3), [`cap_text`] (rule 4, the
//! owner feedback cap) and [`validate`] (rule 1). The tool-argument cap of rule 4 is
//! [`crate::payloads::ToolCallRequested::with_capped_args`], built on [`cut_to`]; `payload_json` applies it before the
//! row's rules. The chain code hashes a payload only after [`validate`] passed (spec 08 §5.2), so the float tag of
//! spec 00's `jv` encoding never occurs in an audit hash. [`check_size`] is rule 5; its limit,
//! `audit.max_payload_size`, comes from the daemon's configuration.

use serde_json::Value;

use crate::AuditError;

/// The character that replaces U+0000 in every string and object key (spec 08 §3.3 rule 3; PostgreSQL JSONB
/// rejects U+0000).
pub const NUL_REPLACEMENT: char = '\u{FFFD}';

/// Owner feedback text is capped at 1 KiB (spec 08 §3.3 rule 4).
pub const FEEDBACK_CAP_BYTES: usize = 1024;

/// Payload keys whose text is free owner text and is capped at [`FEEDBACK_CAP_BYTES`] (spec 08 §3.3 rule 4).
pub const CAPPED_TEXT_FIELDS: &[&str] = &["feedback"];

/// Field names no payload may use (spec 08 §3.3 rule 6).
pub const FORBIDDEN_FIELD_NAMES: &[&str] = &[
    "secret",
    "value",
    "plaintext",
    "password",
    "token",
    "prompt",
    "completion",
    "output",
    "result_text",
];

/// Checks the rules that the hash depends on (spec 08 §3.3 rule 1, §5.2): the payload is a JSON object, holds no
/// floating-point number at any depth (`PayloadNotCanonical("float")`), and holds no U+0000 in a string or key
/// (`PayloadNotCanonical("nul")`; [`normalise`] removes it, so only a payload that skipped it fails here).
pub fn validate(payload: &Value) -> Result<(), AuditError> {
    if !payload.is_object() {
        return Err(AuditError::PayloadNotCanonical("object"));
    }
    validate_value(payload)
}

fn validate_value(v: &Value) -> Result<(), AuditError> {
    match v {
        Value::Null | Value::Bool(_) => Ok(()),
        Value::Number(n) => {
            if n.as_i64().is_some() || n.as_u64().is_some() {
                Ok(())
            } else {
                Err(AuditError::PayloadNotCanonical("float"))
            }
        }
        Value::String(s) => no_nul(s),
        Value::Array(items) => items.iter().try_for_each(validate_value),
        Value::Object(map) => map.iter().try_for_each(|(k, item)| {
            no_nul(k)?;
            validate_value(item)
        }),
    }
}

fn no_nul(s: &str) -> Result<(), AuditError> {
    if s.contains('\0') {
        Err(AuditError::PayloadNotCanonical("nul"))
    } else {
        Ok(())
    }
}

/// Replaces U+0000 with U+FFFD in every string and object key, at any depth (spec 08 §3.3 rule 3).
///
/// Fails with `PayloadNotCanonical("nul key collision")` when two keys of one object become equal, for example
/// `"k\u0000"` beside `"k\u{FFFD}"`: keeping either value would misstate the payload. On an error `payload` is left
/// part-normalised and must be dropped.
pub fn normalise(payload: &mut Value) -> Result<(), AuditError> {
    match payload {
        Value::String(s) => {
            if s.contains('\0') {
                *s = s.replace('\0', "\u{FFFD}");
            }
            Ok(())
        }
        Value::Array(items) => items.iter_mut().try_for_each(normalise),
        Value::Object(map) => {
            if map.keys().any(|k| k.contains('\0')) {
                let old = std::mem::take(map);
                for (k, v) in old {
                    if map.insert(k.replace('\0', "\u{FFFD}"), v).is_some() {
                        return Err(AuditError::PayloadNotCanonical("nul key collision"));
                    }
                }
            }
            map.values_mut().try_for_each(normalise)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

/// Cuts each top-level [`CAPPED_TEXT_FIELDS`] string to at most [`FEEDBACK_CAP_BYTES`] bytes, at a character
/// boundary (spec 08 §3.3 rule 4).
pub fn cap_text(payload: &mut Value) {
    let Value::Object(map) = payload else { return };
    for field in CAPPED_TEXT_FIELDS {
        if let Some(Value::String(s)) = map.get_mut(*field)
            && s.len() > FEEDBACK_CAP_BYTES
        {
            let mut end = FEEDBACK_CAP_BYTES;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            s.truncate(end);
        }
    }
}

/// The size of the payload's canonical encoding: the `jv` bytes of spec 00 §10.2 that `payload_hash` covers.
pub fn canonical_len(payload: &Value) -> usize {
    jv_len(payload)
}

fn jv_len(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 1,
        Value::Number(_) => 9,
        Value::String(s) => 5 + s.len(),
        Value::Array(items) => 5 + items.iter().map(jv_len).sum::<usize>(),
        Value::Object(map) => {
            5 + map
                .iter()
                .map(|(k, item)| 4 + k.len() + jv_len(item))
                .sum::<usize>()
        }
    }
}

/// Cuts `v` to at most `max_bytes` of canonical bytes ([`canonical_len`]), the same way for the same input (spec 08
/// §3.3 rule 4: the result is hashed).
///
/// A value that fits is returned whole. Otherwise the result is a prefix of `v` in canonical order: object entries
/// in key byte order (the order `jv` encodes them), array items in order. Entries and items are kept whole while they
/// fit; the first one that does not is cut in turn (a string at a character boundary, an object or array by the same
/// rule) or left out when not even its empty form fits, and everything after it is dropped. A number, bool or null is
/// never cut, only kept or left out. An object stays an object and an array an array. Returns `None` when not even
/// the empty value of `v`'s kind fits.
pub fn cut_to(v: &Value, max_bytes: usize) -> Option<Value> {
    if jv_len(v) <= max_bytes {
        return Some(v.clone());
    }
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
        Value::String(s) => {
            // jv_len(v) = 5 + s.len() > max_bytes, so end < s.len().
            let mut end = max_bytes.checked_sub(5)?;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            Some(Value::String(s[..end].to_owned()))
        }
        Value::Array(items) => {
            let mut room = max_bytes.checked_sub(5)?;
            let mut kept = Vec::new();
            for item in items {
                let len = jv_len(item);
                if len <= room {
                    kept.push(item.clone());
                    room -= len;
                    continue;
                }
                if let Some(cut) = cut_to(item, room) {
                    kept.push(cut);
                }
                break;
            }
            Some(Value::Array(kept))
        }
        Value::Object(map) => {
            let mut room = max_bytes.checked_sub(5)?;
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            let mut kept = serde_json::Map::new();
            for (k, item) in entries {
                let Some(item_room) = room.checked_sub(4 + k.len()) else {
                    break;
                };
                let len = jv_len(item);
                if len <= item_room {
                    kept.insert(k.clone(), item.clone());
                    room = item_room - len;
                    continue;
                }
                if let Some(cut) = cut_to(item, item_room) {
                    kept.insert(k.clone(), cut);
                }
                break;
            }
            Some(Value::Object(kept))
        }
    }
}

/// Fails with `PayloadTooLarge` when the canonical payload is larger than `max_bytes` (spec 08 §3.3 rule 5,
/// `audit.max_payload_size`, default 16 KiB).
pub fn check_size(payload: &Value, max_bytes: usize) -> Result<(), AuditError> {
    let len = canonical_len(payload);
    if len > max_bytes {
        Err(AuditError::PayloadTooLarge(len))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::canon;
    use serde_json::json;

    /// The canon bytes of a payload as one `Json` field, minus the field's tag and length.
    fn encoded_json_len(payload: &Value) -> usize {
        let empty = canon::Encoder::new("test.payload").unwrap().finish().len();
        encoded_bytes(payload).len() - empty - 5
    }

    #[test]
    fn floats_rejected_at_any_depth() {
        assert!(matches!(
            validate(&json!({"a": 1.5})),
            Err(AuditError::PayloadNotCanonical("float"))
        ));
        assert!(matches!(
            validate(&json!({"a": {"b": [1, 2.0]}})),
            Err(AuditError::PayloadNotCanonical("float"))
        ));
        assert!(
            validate(&json!({"a": -1, "b": u64::MAX, "c": i64::MIN, "d": null, "e": true})).is_ok()
        );
    }

    #[test]
    fn vector_a10_float_payload_not_canonical() {
        // Spec 08 §5.5 A10: payload_hash("x.y", 1, {"a":1.5}) → Err(PayloadNotCanonical("float")); the chain's
        // payload_hash runs this validation first (§5.2).
        let err = validate(&json!({"a": 1.5})).unwrap_err();
        assert_eq!(err.to_string(), "payload not canonical: float");
    }

    #[test]
    fn payload_must_be_an_object() {
        for v in [json!(1), json!("x"), json!([]), json!(null)] {
            assert!(matches!(
                validate(&v),
                Err(AuditError::PayloadNotCanonical("object"))
            ));
        }
    }

    #[test]
    fn nul_replaced_in_strings_and_keys() {
        let mut v = json!({"a\u{0}": ["x\u{0}y", {"k": "\u{0}"}], "n": 1});
        assert!(matches!(
            validate(&v),
            Err(AuditError::PayloadNotCanonical("nul"))
        ));
        normalise(&mut v).unwrap();
        assert_eq!(
            v,
            json!({"a\u{FFFD}": ["x\u{FFFD}y", {"k": "\u{FFFD}"}], "n": 1})
        );
        assert!(validate(&v).is_ok());
        let mut key_only = json!({"x": {"\u{0}": 1}});
        assert!(matches!(
            validate(&key_only),
            Err(AuditError::PayloadNotCanonical("nul"))
        ));
        normalise(&mut key_only).unwrap();
        assert_eq!(key_only, json!({"x": {"\u{FFFD}": 1}}));
    }

    #[test]
    fn nul_key_collision_fails() {
        for mut v in [
            json!({"k\u{0}": 1, "k\u{FFFD}": 2}),
            json!({"a": [{"\u{0}": 1, "\u{FFFD}": 2}]}),
        ] {
            assert!(matches!(
                normalise(&mut v),
                Err(AuditError::PayloadNotCanonical("nul key collision"))
            ));
        }
        // Two keys that differ elsewhere do not collide.
        let mut v = json!({"a\u{0}": 1, "b\u{FFFD}": 2});
        normalise(&mut v).unwrap();
        assert_eq!(v, json!({"a\u{FFFD}": 1, "b\u{FFFD}": 2}));
    }

    #[test]
    fn cut_to_keeps_a_value_that_fits() {
        let v = json!({"b": [1, "x"], "a": null});
        assert_eq!(cut_to(&v, canonical_len(&v)), Some(v.clone()));
        assert_eq!(cut_to(&json!(7), 9), Some(json!(7)));
    }

    #[test]
    fn cut_to_keeps_a_prefix_in_key_byte_order() {
        // "B" (0x42) sorts before "a" (0x61); the cut stops at "a" and drops "b".
        let v = json!({"b": "later", "a": "x".repeat(100), "B": true});
        // 5 (object) + 6 ("B": true) + 5 + 5 ("a" and its string header) + 9 characters.
        let cut = cut_to(&v, 30).unwrap();
        assert_eq!(cut, json!({"B": true, "a": "x".repeat(9)}));
        assert_eq!(canonical_len(&cut), 30);
        // Not even the key "a" (at 15), or "a" with an empty string (at 20), fits: only "B" is left.
        assert_eq!(cut_to(&v, 15), Some(json!({"B": true})));
        assert_eq!(cut_to(&v, 20), Some(json!({"B": true})));
        // Not even an empty object fits.
        assert_eq!(cut_to(&v, 4), None);
    }

    #[test]
    fn cut_to_drops_scalars_that_do_not_fit_and_everything_after() {
        // "a": 1 needs 4 + 1 + 9 bytes; with 13 left after the header it is dropped, and "b" with it, although "b"
        // alone would fit.
        let v = json!({"a": 1, "b": null});
        assert_eq!(cut_to(&v, 18), Some(json!({})));
        assert_eq!(cut_to(&json!(1), 8), None);
        assert_eq!(cut_to(&json!(null), 0), None);
    }

    #[test]
    fn cut_to_cuts_nested_values_and_arrays() {
        let v = json!({"a": {"x": "y".repeat(50), "z": 1}, "b": [1, 2]});
        // 5 + (4 + 1) + inner object: 5 + (4 + 1) + 5 + 20 characters = 45.
        let cut = cut_to(&v, 45).unwrap();
        assert_eq!(cut, json!({"a": {"x": "y".repeat(20)}}));
        let arr = json!(["abc", "defgh", 3]);
        // 5 + 8 ("abc") + 5 + 2 characters of "defgh".
        assert_eq!(cut_to(&arr, 20), Some(json!(["abc", "de"])));
        assert_eq!(cut_to(&arr, 12), Some(json!(["ab"])));
        assert_eq!(cut_to(&arr, 9), Some(json!([])));
    }

    #[test]
    fn cut_to_string_ends_at_a_char_boundary() {
        let v = json!("é".repeat(10)); // 20 bytes, 25 canonical
        assert_eq!(cut_to(&v, 10), Some(json!("éé")));
        assert_eq!(cut_to(&v, 5), Some(json!("")));
        assert_eq!(cut_to(&v, 4), None);
    }

    #[test]
    fn cut_to_never_exceeds_the_limit() {
        let v = json!({
            "args": {"path": "/tmp/ü", "n": [1, 2, 3], "deep": {"k": ["é".repeat(30), true, null]}},
            "z": "end",
        });
        let full = canonical_len(&v);
        for max in 0..=full + 1 {
            match cut_to(&v, max) {
                Some(cut) => {
                    assert!(canonical_len(&cut) <= max, "max {max}");
                    assert!(cut.is_object());
                    assert_eq!(cut_to(&v, max), Some(cut), "deterministic at {max}");
                }
                None => assert!(max < 5, "max {max}"),
            }
        }
        assert_eq!(cut_to(&v, full), Some(v));
    }

    #[test]
    fn feedback_capped_at_a_char_boundary() {
        let long = "é".repeat(600); // 1,200 bytes, two bytes per char
        let mut v = json!({"feedback": long, "other": "x".repeat(2000)});
        cap_text(&mut v);
        let capped = v["feedback"].as_str().unwrap();
        assert_eq!(capped.len(), 1024);
        assert!(capped.chars().all(|c| c == 'é'));
        assert_eq!(v["other"].as_str().unwrap().len(), 2000);
        let mut odd = json!({"feedback": format!("a{}", "é".repeat(600))});
        cap_text(&mut odd);
        assert_eq!(odd["feedback"].as_str().unwrap().len(), 1023);
        let mut short = json!({"feedback": "ok"});
        cap_text(&mut short);
        assert_eq!(short, json!({"feedback": "ok"}));
        let mut not_object = json!([1]);
        cap_text(&mut not_object);
        assert_eq!(not_object, json!([1]));
    }

    #[test]
    fn canonical_len_matches_the_encoder() {
        for v in [
            json!({}),
            json!({"a": null, "b": [true, false, 1, -2, u64::MAX], "c": {"d": "ünï"}, "e": []}),
            json!({"args": {"path": "/tmp/x", "n": [1, 2, 3]}}),
        ] {
            assert_eq!(canonical_len(&v), encoded_json_len(&v));
        }
    }

    #[test]
    fn size_limit() {
        let v = json!({"a": "x".repeat(100)});
        let len = canonical_len(&v);
        assert!(check_size(&v, len).is_ok());
        assert!(matches!(check_size(&v, len - 1), Err(AuditError::PayloadTooLarge(n)) if n == len));
    }

    #[test]
    fn empty_array_and_empty_object_differ() {
        assert_ne!(
            encoded_bytes(&json!({"a": []})),
            encoded_bytes(&json!({"a": {}}))
        );
    }

    fn encoded_bytes(v: &Value) -> Vec<u8> {
        let mut e = canon::Encoder::new("test.payload").unwrap();
        e.field(1, canon::Value::Json(v)).unwrap();
        e.finish()
    }
}
