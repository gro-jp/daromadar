//! Name, key and payload limits (spec 01 §3, §4, §8, DDL of §10.1).
//!
//! The context checks them before any store call; stores check them again on their external (unfenced) entry
//! points so that a caller that bypasses the wrappers gets the same answer from every store.
//!
//! Text that a store keeps must not contain U+0000: PostgreSQL `JSONB` rejects `\u0000` (SQLSTATE 22P05) and
//! `TEXT` rejects the byte (22021). Payloads containing it are refused with [`ZaaminError::NulCharacter`]
//! ([`check_storable`], also part of [`check_payload`]); keys and labels with it are invalid names; failure and
//! rejection messages and cancel reasons have it removed ([`truncate_message`], [`strip_nul`]).

use crate::error::ZaaminError;

/// Default `payload_max_bytes` (1 MiB, spec 01 §3, §9.1).
pub const DEFAULT_PAYLOAD_MAX_BYTES: u32 = 1_048_576;
/// Maximum length in bytes of step, promise and timer names.
pub const MAX_OP_NAME_BYTES: usize = 256;
/// Maximum length in bytes of a lock key.
pub const MAX_LOCK_KEY_BYTES: usize = 256;
/// Maximum length in bytes of an idempotency key.
pub const MAX_IDEMPOTENCY_KEY_BYTES: usize = 256;
/// Maximum length in bytes of a resolver label (`by`, stored as `settled_by`).
pub const MAX_SETTLED_BY_BYTES: usize = 128;
/// Maximum length in bytes of a schedule name.
pub const MAX_SCHEDULE_NAME_BYTES: usize = 256;
/// Maximum length in bytes of a failure message (`RunFailure`, `StepFailure`, `Rejection`).
pub const MAX_FAILURE_MESSAGE_BYTES: usize = 4096;
/// Promise-name prefixes reserved for the engine.
pub const RESERVED_PROMISE_PREFIXES: [&str; 2] = ["zaamin:", "child:"];

/// Checks a step, promise or timer name: 1..=256 bytes of printable ASCII (`0x20..=0x7E`).
///
/// `what` names the kind in the error (`step_name`, `promise_name`, `timer_name`).
pub fn validate_op_name(what: &'static str, name: &str) -> Result<(), ZaaminError> {
    let ok = (1..=MAX_OP_NAME_BYTES).contains(&name.len())
        && name.bytes().all(|b| (0x20..=0x7E).contains(&b));
    if ok {
        Ok(())
    } else {
        Err(ZaaminError::InvalidName { what })
    }
}

/// Checks a promise name given by workflow or resolver code: the op-name rules, and no reserved prefix.
pub fn validate_user_promise_name(name: &str) -> Result<(), ZaaminError> {
    validate_op_name("promise_name", name)?;
    if is_reserved_promise_name(name) {
        return Err(ZaaminError::ReservedName);
    }
    Ok(())
}

/// True if `name` starts with an engine-reserved prefix.
#[must_use]
pub fn is_reserved_promise_name(name: &str) -> bool {
    RESERVED_PROMISE_PREFIXES
        .iter()
        .any(|p| name.starts_with(p))
}

/// Checks a lock key: 1..=256 bytes, no U+0000.
pub fn validate_lock_key(key: &str) -> Result<(), ZaaminError> {
    if (1..=MAX_LOCK_KEY_BYTES).contains(&key.len()) && !key.contains('\0') {
        Ok(())
    } else {
        Err(ZaaminError::InvalidName { what: "lock_key" })
    }
}

/// Checks an idempotency key: at most 256 bytes, no U+0000.
pub fn validate_idempotency_key(key: &str) -> Result<(), ZaaminError> {
    if key.len() <= MAX_IDEMPOTENCY_KEY_BYTES && !key.contains('\0') {
        Ok(())
    } else {
        Err(ZaaminError::InvalidName {
            what: "idempotency_key",
        })
    }
}

/// Checks a resolver label: at most 128 bytes, no U+0000.
pub fn validate_settled_by(by: &str) -> Result<(), ZaaminError> {
    if by.len() <= MAX_SETTLED_BY_BYTES && !by.contains('\0') {
        Ok(())
    } else {
        Err(ZaaminError::InvalidName { what: "settled_by" })
    }
}

/// Checks a failure code: `[a-z0-9_]{1,64}`.
pub fn validate_failure_code(code: &str) -> Result<(), ZaaminError> {
    let ok = (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(ZaaminError::InvalidFailureCode)
    }
}

/// `s` without U+0000 characters (free text that a store keeps as `TEXT` or inside `JSONB`).
#[must_use]
pub fn strip_nul(s: &str) -> String {
    s.replace('\0', "")
}

/// Removes U+0000 from a failure message and truncates it to at most [`MAX_FAILURE_MESSAGE_BYTES`], on a
/// character boundary.
#[must_use]
pub fn truncate_message(message: &str) -> String {
    let message = strip_nul(message);
    if message.len() <= MAX_FAILURE_MESSAGE_BYTES {
        return message;
    }
    let mut end = MAX_FAILURE_MESSAGE_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message[..end].to_owned()
}

/// Serialized size of `value` in bytes (compact `serde_json` form).
#[must_use]
pub fn serialized_len(value: &serde_json::Value) -> u64 {
    struct Counter(u64);
    impl std::fmt::Write for Counter {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 += s.len() as u64;
            Ok(())
        }
    }
    let mut c = Counter(0);
    // `Value`'s `Display` is the compact serde_json form. It is compiled inside serde_json (not monomorphized
    // here), so a megabyte payload is measured at the dependency's optimization level even in debug builds.
    // Counting cannot fail.
    let _ = std::fmt::write(&mut c, format_args!("{value}"));
    c.0
}

/// Fails with [`ZaaminError::NulCharacter`] when any string or object key in `value` contains U+0000.
pub fn check_storable(what: &'static str, value: &serde_json::Value) -> Result<(), ZaaminError> {
    use serde_json::Value;
    let nul = || ZaaminError::NulCharacter { what };
    // An explicit stack: values built in memory (not parsed) have no nesting limit.
    let mut stack = vec![value];
    while let Some(v) = stack.pop() {
        match v {
            Value::String(s) if s.contains('\0') => return Err(nul()),
            Value::Array(a) => stack.extend(a),
            Value::Object(m) => {
                for (k, v) in m {
                    if k.contains('\0') {
                        return Err(nul());
                    }
                    stack.push(v);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    Ok(())
}

/// Fails with [`ZaaminError::PayloadTooLarge`] when `value` serializes to more than `max_bytes`, and with
/// [`ZaaminError::NulCharacter`] when it contains U+0000 ([`check_storable`]).
pub fn check_payload(
    what: &'static str,
    value: &serde_json::Value,
    max_bytes: u32,
) -> Result<(), ZaaminError> {
    let size = serialized_len(value);
    let max = u64::from(max_bytes);
    if size > max {
        return Err(ZaaminError::PayloadTooLarge { what, size, max });
    }
    check_storable(what, value)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn op_names() {
        assert!(validate_op_name("step_name", "compose email #1").is_ok());
        assert!(validate_op_name("step_name", &"x".repeat(256)).is_ok());
        assert_eq!(
            validate_op_name("step_name", &"x".repeat(257)),
            Err(ZaaminError::InvalidName { what: "step_name" })
        );
        assert!(validate_op_name("step_name", "").is_err());
        assert!(validate_op_name("step_name", "tab\there").is_err());
        assert!(validate_op_name("step_name", "ümlaut").is_err());
    }

    #[test]
    fn reserved_promise_names() {
        assert!(validate_user_promise_name("approval:123").is_ok());
        assert_eq!(
            validate_user_promise_name("zaamin:x"),
            Err(ZaaminError::ReservedName)
        );
        assert_eq!(
            validate_user_promise_name("child:x"),
            Err(ZaaminError::ReservedName)
        );
        assert!(validate_user_promise_name("").is_err());
        assert!(is_reserved_promise_name("child:a"));
        assert!(!is_reserved_promise_name("children"));
    }

    #[test]
    fn keys_and_labels() {
        assert!(validate_lock_key("ü").is_ok());
        assert!(validate_lock_key("").is_err());
        assert!(validate_lock_key(&"k".repeat(257)).is_err());
        assert!(validate_idempotency_key(&"k".repeat(256)).is_ok());
        assert!(validate_idempotency_key(&"k".repeat(257)).is_err());
        assert!(validate_settled_by("console:actor:1").is_ok());
        assert!(validate_settled_by(&"b".repeat(129)).is_err());
        assert!(validate_lock_key("a\0b").is_err());
        assert!(validate_idempotency_key("a\0b").is_err());
        assert!(validate_settled_by("a\0b").is_err());
    }

    #[test]
    fn nul_characters() {
        assert_eq!(strip_nul("a\0b\0"), "ab");
        assert_eq!(truncate_message("x\0y"), "xy");
        let long = format!("\0{}", "a".repeat(4096));
        assert_eq!(truncate_message(&long), "a".repeat(4096));
        let nul = |what| Err(ZaaminError::NulCharacter { what });
        assert!(check_storable("input", &json!({"a": [1, null, true, "ok", {"b": "c"}]})).is_ok());
        assert_eq!(check_storable("input", &json!("a\0b")), nul("input"));
        assert_eq!(check_storable("labels", &json!({"k\0": 1})), nul("labels"));
        assert_eq!(
            check_storable("output", &json!([[{"x": ["\0"]}]])),
            nul("output")
        );
        assert_eq!(check_payload("output", &json!(["\0"]), 64), nul("output"));
        // The size check comes first.
        assert!(matches!(
            check_payload("output", &json!(["\0"]), 2),
            Err(ZaaminError::PayloadTooLarge { .. })
        ));
        let mut deep = json!("\0");
        for _ in 0..200 {
            deep = json!([deep]);
        }
        assert_eq!(check_storable("input", &deep), nul("input"));
    }

    #[test]
    fn failure_codes_and_messages() {
        assert!(validate_failure_code("input_decode").is_ok());
        assert!(validate_failure_code("a9_").is_ok());
        assert!(validate_failure_code("").is_err());
        assert!(validate_failure_code("Bad").is_err());
        assert!(validate_failure_code(&"a".repeat(65)).is_err());
        assert_eq!(truncate_message("short"), "short");
        let long = format!("{}é", "a".repeat(4095)); // 4097 bytes, 'é' straddles the limit
        assert_eq!(truncate_message(&long).len(), 4095);
        assert_eq!(truncate_message(&"a".repeat(5000)).len(), 4096);
    }

    #[test]
    fn payload_size() {
        assert_eq!(
            serialized_len(&json!({"a": [1, "x"]})),
            r#"{"a":[1,"x"]}"#.len() as u64
        );
        assert!(check_payload("input", &json!("abc"), 5).is_ok());
        assert_eq!(
            check_payload("input", &json!("abcd"), 5),
            Err(ZaaminError::PayloadTooLarge {
                what: "input",
                size: 6,
                max: 5
            })
        );
    }
}
