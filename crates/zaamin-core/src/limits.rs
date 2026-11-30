//! Name, key and payload limits (spec 01 §3, §4, §8, DDL of §10.1).
//!
//! The context checks them before any store call; stores check them again on their external (unfenced) entry
//! points so that a caller that bypasses the wrappers gets the same answer from every store.
//!
//! Text that a store keeps must not contain U+0000: PostgreSQL `JSONB` rejects `\u0000` (SQLSTATE 22P05) and
//! `TEXT` rejects the byte (22021). Payloads containing it are refused with [`ZaaminError::NulCharacter`]
//! ([`check_storable`], also part of [`check_payload`]); keys and labels with it are invalid names; failure and
//! rejection messages and cancel reasons have it removed ([`truncate_message`], [`strip_nul`]).

//! Text is not the only thing a store can refuse or rewrite. Every stored JSON value is therefore also
//! - at most [`MAX_JSON_DEPTH`] containers deep ([`ZaaminError::PayloadTooDeep`]): `serde_json` refuses to parse
//!   more than 127 nested containers, so a deeper value could be written and never read back;
//! - normalized ([`normalize_json`]): the numbers PostgreSQL `JSONB` rewrites are rewritten in memory first, so a
//!   value observed live, the stored value and the value a replay reads are equal in every store.

use crate::error::ZaaminError;

/// Deepest container nesting of a stored JSON value (a scalar has depth 0, `[]` depth 1). `serde_json` parses up
/// to 127 levels; the margin leaves room for the engine's wrappers (a settlement adds one level).
pub const MAX_JSON_DEPTH: usize = 100;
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

/// Idempotency-key prefix reserved for the engine: the keys of cron tick runs
/// ([`crate::cron::tick_idempotency_key`]).
pub const RESERVED_KEY_PREFIX: &str = "cron:";

/// Prefix of the idempotency keys of child runs (`child:{parent_run_id}:{name}`, spec 01 §5.7). `enqueue` refuses it;
/// `enqueue_child` uses it.
pub const CHILD_KEY_PREFIX: &str = "child:";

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

/// Checks an idempotency key given by a caller: the rules of [`validate_idempotency_key`], and not in the keyspace of
/// cron ticks ([`RESERVED_KEY_PREFIX`], `ReservedName`). A run that took a tick's key would stand in for the tick's
/// run (G9).
pub fn validate_user_idempotency_key(key: &str) -> Result<(), ZaaminError> {
    validate_idempotency_key(key)?;
    if key.starts_with(RESERVED_KEY_PREFIX) {
        return Err(ZaaminError::ReservedName);
    }
    Ok(())
}

/// Checks a lease length: at most `i64::MAX` ms (`InvalidConfig { field: "lease_ms" }` above it), returned as `i64`.
/// The expiry `store now + lease_ms` saturates at `i64::MAX` in every store.
pub fn validate_lease_ms(lease_ms: u64) -> Result<i64, ZaaminError> {
    i64::try_from(lease_ms).map_err(|_| ZaaminError::InvalidConfig { field: "lease_ms" })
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

/// Checks a child name within `parent`: the op-name rules for the name and its promise `child:{name}`, and the
/// 256-byte limit for its idempotency key `child:{parent}:{name}`. The key is the longest of the three, so a child
/// name has at most 213 bytes.
pub fn validate_child_name(parent: &crate::ids::RunId, name: &str) -> Result<(), ZaaminError> {
    const WHAT: &str = "child_name";
    validate_op_name(WHAT, name)?;
    validate_op_name(WHAT, &crate::handles::child_promise_name(name))?;
    validate_idempotency_key(&crate::handles::child_idempotency_key(parent, name))
        .map_err(|_| ZaaminError::InvalidName { what: WHAT })
}

/// `code` as a valid failure code (`[a-z0-9_]{1,64}`, spec 01 §4): U+0000 removed, ASCII letters lowercased, every
/// other character replaced by `_`, cut to 64 bytes; a code with nothing left is `unspecified`. A valid code is
/// unchanged. Codes of step and run failures come from free-form public fields, so the engine and the stores apply
/// it instead of refusing the failure.
#[must_use]
pub fn sanitize_failure_code(code: &str) -> String {
    let out: String = code
        .chars()
        .filter(|c| *c != '\0')
        .take(64)
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9') => c,
            _ => '_',
        })
        .collect();
    if out.is_empty() {
        "unspecified".to_owned()
    } else {
        out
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

/// Fails with [`ZaaminError::NulCharacter`] when any string or object key in `value` contains U+0000, else with
/// [`ZaaminError::PayloadTooDeep`] when `value` nests more than [`MAX_JSON_DEPTH`] containers.
pub fn check_storable(what: &'static str, value: &serde_json::Value) -> Result<(), ZaaminError> {
    use serde_json::Value;
    let nul = || ZaaminError::NulCharacter { what };
    // An explicit stack: values built in memory (not parsed) have no nesting limit.
    let mut stack = vec![(value, 0_usize)];
    while let Some((v, depth)) = stack.pop() {
        match v {
            Value::String(s) if s.contains('\0') => return Err(nul()),
            Value::Array(a) => stack.extend(a.iter().map(|v| (v, depth + 1))),
            Value::Object(m) => {
                for (k, v) in m {
                    if k.contains('\0') {
                        return Err(nul());
                    }
                    stack.push((v, depth + 1));
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    check_depth(what, value)
}

/// Fails with [`ZaaminError::PayloadTooDeep`] when `value` nests more than [`MAX_JSON_DEPTH`] containers.
fn check_depth(what: &'static str, value: &serde_json::Value) -> Result<(), ZaaminError> {
    use serde_json::Value;
    let mut stack = vec![(value, 0_usize)];
    while let Some((v, outer)) = stack.pop() {
        if !matches!(v, Value::Array(_) | Value::Object(_)) {
            continue;
        }
        let depth = outer + 1;
        if depth > MAX_JSON_DEPTH {
            return Err(ZaaminError::PayloadTooDeep {
                what,
                max: MAX_JSON_DEPTH,
            });
        }
        match v {
            Value::Array(a) => stack.extend(a.iter().map(|v| (v, depth))),
            Value::Object(m) => stack.extend(m.values().map(|v| (v, depth))),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    Ok(())
}

/// Rewrites every number in `value` to the form that PostgreSQL `JSONB` gives back, so that a value is the same
/// before it is stored, in every store, and after it is read again. `JSONB` keeps numbers as exact decimals and
/// prints them without an exponent or a negative zero, so a float that `serde_json` prints with a positive exponent
/// (`1e18`) comes back as an integer (as an `i64` or `u64` when it fits), and `-0.0` as `0.0`. Every other number is
/// unchanged: `zaamin-core` enables `serde_json`'s `float_roundtrip`, so parsing a printed float gives it back
/// exactly. Idempotent.
pub fn normalize_json(value: &mut serde_json::Value) {
    use serde_json::Value;
    let mut stack = vec![value];
    while let Some(v) = stack.pop() {
        match v {
            Value::Number(n) => {
                if let Some(stored) = stored_number(n) {
                    *n = stored;
                }
            }
            Value::Array(a) => stack.extend(a.iter_mut()),
            Value::Object(m) => stack.extend(m.values_mut()),
            Value::Null | Value::Bool(_) | Value::String(_) => {}
        }
    }
}

/// [`normalize_json`] by value.
#[must_use]
pub fn normalized_json(mut value: serde_json::Value) -> serde_json::Value {
    normalize_json(&mut value);
    value
}

/// The number `JSONB` gives back for `n`, if it is another one.
fn stored_number(n: &serde_json::Number) -> Option<serde_json::Number> {
    if !n.is_f64() {
        return None;
    }
    let x = n.as_f64()?;
    if x == 0.0 {
        return x
            .is_sign_negative()
            .then(|| serde_json::Number::from_f64(0.0))?;
    }
    if x.fract() != 0.0 {
        return None;
    }
    // "d.ddde+17" → the digits, padded with zeros to the exponent.
    let text = n.to_string();
    let (mantissa, exp) = text.split_once(['e', 'E'])?;
    let exp: usize = exp.strip_prefix('+').unwrap_or(exp).parse().ok()?;
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let zeros = exp.checked_sub(frac.len())?;
    let digits = format!("{int}{frac}{}", "0".repeat(zeros));
    digits
        .parse::<i64>()
        .map(serde_json::Number::from)
        .or_else(|_| digits.parse::<u64>().map(serde_json::Number::from))
        .ok()
}

/// The checks of a journal entry's output that the store writes as given (local, `child` and `lock_release`
/// entries): no U+0000 and bounded nesting.
pub fn check_entry_output(output: Option<&serde_json::Value>) -> Result<(), ZaaminError> {
    output.map_or(Ok(()), |v| check_storable("entry_output", v))
}

/// Fails with [`ZaaminError::PayloadTooDeep`] when `value` nests more than [`MAX_JSON_DEPTH`] containers, with
/// [`ZaaminError::PayloadTooLarge`] when it serializes to more than `max_bytes`, and with
/// [`ZaaminError::NulCharacter`] when it contains U+0000 ([`check_storable`]).
pub fn check_payload(
    what: &'static str,
    value: &serde_json::Value,
    max_bytes: u32,
) -> Result<(), ZaaminError> {
    // First, and without recursion: measuring a value recurses into it.
    check_depth(what, value)?;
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
    fn tick_keys_are_reserved() {
        let id = crate::ids::ScheduleId(uuid::Uuid::from_u128(7));
        let key = crate::cron::tick_idempotency_key(&id, i64::MIN);
        assert_eq!(validate_idempotency_key(&key), Ok(()));
        for k in [key.as_str(), "cron:", "cron:x"] {
            assert_eq!(
                validate_user_idempotency_key(k),
                Err(ZaaminError::ReservedName)
            );
        }
        for k in ["", "cron", "Cron:x", "x:cron:", "child:x"] {
            assert_eq!(validate_user_idempotency_key(k), Ok(()));
        }
        assert_eq!(
            validate_user_idempotency_key(&"k".repeat(257)),
            Err(ZaaminError::InvalidName {
                what: "idempotency_key"
            })
        );
    }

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
    fn lease_lengths() {
        assert_eq!(validate_lease_ms(30_000), Ok(30_000));
        assert_eq!(validate_lease_ms(i64::MAX.unsigned_abs()), Ok(i64::MAX));
        assert_eq!(
            validate_lease_ms(i64::MAX.unsigned_abs() + 1),
            Err(ZaaminError::InvalidConfig { field: "lease_ms" })
        );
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

    fn nested(depth: usize, inner: serde_json::Value) -> serde_json::Value {
        (0..depth).fold(inner, |v, i| {
            if i % 2 == 0 {
                json!([v])
            } else {
                json!({ "k": v })
            }
        })
    }

    #[test]
    fn nesting_is_bounded_and_decodes() {
        let deep = |what| {
            Err(ZaaminError::PayloadTooDeep {
                what,
                max: MAX_JSON_DEPTH,
            })
        };
        let ok = nested(MAX_JSON_DEPTH, json!(1));
        assert_eq!(check_storable("input", &ok), Ok(()));
        assert_eq!(check_payload("input", &ok, 4096), Ok(()));
        let over = nested(MAX_JSON_DEPTH + 1, json!(1));
        assert_eq!(check_storable("input", &over), deep("input"));
        assert_eq!(check_payload("input", &over, 4096), deep("input"));
        assert_eq!(
            check_payload("input", &over, 1),
            deep("input"),
            "the depth is checked before the size is measured"
        );
        assert_eq!(check_entry_output(Some(&over)), deep("entry_output"));
        assert_eq!(check_entry_output(None), Ok(()));
        // The bound and every wrapper the engine adds stay below serde_json's parser limit.
        let settlement = crate::promise::PromiseSettlement::Resolved(ok);
        let text = serde_json::to_string(&[Some(settlement)]).unwrap();
        assert!(serde_json::from_slice::<serde_json::Value>(text.as_bytes()).is_ok());
        let text = nested(128, json!(1)).to_string();
        assert!(serde_json::from_slice::<serde_json::Value>(text.as_bytes()).is_err());
    }

    #[test]
    fn numbers_take_their_stored_form() {
        let norm = |v: serde_json::Value| normalized_json(v).to_string();
        assert_eq!(norm(json!(1e18)), "1000000000000000000");
        assert_eq!(norm(json!(-1.5e17)), "-150000000000000000");
        assert_eq!(norm(json!(1e19)), "10000000000000000000");
        assert!(
            normalized_json(json!(1e20)).is_f64(),
            "no integer type holds it"
        );
        assert_eq!(norm(json!(123_456_789_012_345_680.0)), "123456789012345680");
        assert_eq!(norm(json!(-0.0)), "0.0");
        assert_eq!(
            norm(json!({"a": [{"b": 2e18}, "2e18", null, true]})),
            r#"{"a":[{"b":2000000000000000000},"2e18",null,true]}"#
        );
        for same in [
            json!(1.5),
            json!(100.0),
            json!(1e-7),
            json!(5e-324),
            json!(f64::MAX),
            json!(u64::MAX),
            json!(i64::MIN),
            json!(0.1 + 0.2),
        ] {
            assert_eq!(normalized_json(same.clone()), same);
        }
    }

    /// Every finite float of a pseudo-random sequence of `n`, normalized, parses back to itself from its own text
    /// (needs `float_roundtrip`).
    fn floats_round_trip(n: u32) {
        let mut bits = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..n {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            let x = f64::from_bits(bits);
            if !x.is_finite() {
                continue;
            }
            let v = normalized_json(json!(x));
            let back: serde_json::Value = serde_json::from_str(&v.to_string()).unwrap();
            assert_eq!(back, v);
            assert_eq!(normalized_json(back), v, "idempotent");
            assert_eq!(v.as_f64().map(f64::to_bits), Some(x.to_bits()));
        }
    }

    #[test]
    fn normalized_floats_round_trip() {
        floats_round_trip(2_000);
    }

    mod slow {
        //! Slow tier: the same floats, ten times as many (too much CPU for the fast tier's 100 ms per test).

        #[test]
        fn normalized_floats_round_trip() {
            super::floats_round_trip(20_000);
        }
    }

    #[test]
    fn child_names() {
        let parent = crate::ids::RunId(uuid::Uuid::from_u128(1));
        let bad = Err(ZaaminError::InvalidName { what: "child_name" });
        assert_eq!(validate_child_name(&parent, &"c".repeat(213)), Ok(()));
        assert_eq!(validate_child_name(&parent, &"c".repeat(214)), bad);
        assert_eq!(validate_child_name(&parent, &"c".repeat(251)), bad);
        assert_eq!(validate_child_name(&parent, ""), bad);
    }

    #[test]
    fn failure_codes_are_sanitized() {
        for (raw, want) in [
            ("http_503", "http_503"),
            ("BAD CODE!", "bad_code_"),
            ("bad\0", "bad"),
            ("é-1", "__1"),
            ("", "unspecified"),
            ("\0", "unspecified"),
        ] {
            assert_eq!(sanitize_failure_code(raw), want);
            assert!(validate_failure_code(want).is_ok());
        }
        let long = sanitize_failure_code(&"é".repeat(90));
        assert_eq!(long, "_".repeat(64));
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
