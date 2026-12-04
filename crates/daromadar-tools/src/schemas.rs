//! The JSON Schema subset the tool schemas use (spec 16 §5.3), and its validator.
//!
//! Schemas use only the keywords in [`ALLOWED_KEYWORDS`]. Until probe PR-16-08 has passed (spec 11 decision 62,
//! spec 16 decision 68) the published schemas also leave out [`WITHHELD_KEYWORDS`] (`format`, `propertyNames`);
//! a handler checks what such a keyword would have said (at M2 only `artifact_read`'s `artifact_id`, a UUID).
//!
//! [`validate`] checks an argument object against a schema and returns the object with every `default` filled in.
//! It evaluates the keywords in [`EVALUATED_KEYWORDS`], including an `additionalProperties` that is a schema
//! (each extra value is checked against it). It accepts but does not evaluate [`HAND_CHECKED_KEYWORDS`]: `pattern`
//! and `propertyNames` need a regular-expression engine and `format` a format table that this crate does not
//! have, so the parser of each tool that uses one checks it by hand, the catalog test
//! `every_hand_checked_keyword_has_a_hand_check` lists every use, and the fixture arguments of the tool
//! (`testdata/args/`) prove each check. Any other keyword, or a listed keyword whose value has a shape the validator
//! does not read (a fractional `maximum`, a negative `maxLength`, an `enum` that is not an array), makes that part
//! of the schema unsupported: the argument it covers fails closed with "has a schema this tool does not support"
//! instead of passing unchecked, and [`unsupported_subschemas`] lets a test find such a schema before it ships.
//!
//! Integers are JSON numbers without a fraction or exponent form that `serde_json` reads as `i64` or `u64`; a float
//! is never an integer (no schema has a `number` type, so the normalised arguments hold no float, spec 16 §7.5).
//! Lengths count Unicode scalar values.

use crate::parse::{ArgProblem, ArgProblems};
use serde_json::{Map, Value};

/// The keywords a tool schema may use (spec 16 §5.3).
pub const ALLOWED_KEYWORDS: &[&str] = &[
    "additionalProperties",
    "default",
    "description",
    "enum",
    "format",
    "items",
    "maxItems",
    "maxLength",
    "maxProperties",
    "maximum",
    "minItems",
    "minLength",
    "minimum",
    "pattern",
    "properties",
    "required",
    "type",
];

/// Keywords the schemas M2 publishes leave out until PR-16-08 passes (spec 16 §5.3).
pub const WITHHELD_KEYWORDS: &[&str] = &["format", "propertyNames"];

/// The keywords [`validate`] evaluates (`description` is an annotation and only has to be a string).
pub const EVALUATED_KEYWORDS: &[&str] = &[
    "additionalProperties",
    "default",
    "description",
    "enum",
    "items",
    "maxItems",
    "maxLength",
    "maxProperties",
    "maximum",
    "minItems",
    "minLength",
    "minimum",
    "properties",
    "required",
    "type",
];

/// The keywords [`validate`] accepts but leaves to the tool's parser (`propertyNames` is spec 16 §5.4.18's one
/// exception to the §5.3 list).
pub const HAND_CHECKED_KEYWORDS: &[&str] = &["format", "pattern", "propertyNames"];

/// The problem of an argument whose schema the validator cannot enforce.
const UNSUPPORTED: &str = "has a schema this tool does not support";

/// Validates `args` against an object `schema`; returns the arguments with defaults applied.
///
/// # Errors
///
/// The problems found, each with an RFC 6901 pointer (at most [`ArgProblems::MAX`]). A root that is not a
/// supported object schema gives one problem at the empty pointer.
pub fn validate(
    schema: &Value,
    args: &Map<String, Value>,
) -> Result<Map<String, Value>, ArgProblems> {
    let mut problems = ArgProblems::default();
    let normalized =
        if supported(schema) && schema.get("type").and_then(Value::as_str) == Some("object") {
            check_object(schema, args, "", &mut problems)
        } else {
            problems.push(ArgProblem::new("", UNSUPPORTED));
            Map::new()
        };
    if problems.is_empty() {
        Ok(normalized)
    } else {
        Err(problems)
    }
}

/// Escapes one key for an RFC 6901 pointer (`~` → `~0`, `/` → `~1`).
pub fn pointer_child(parent: &str, key: &str) -> String {
    format!("{parent}/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// `true` when [`validate`] can enforce everything `schema` says at this level: an object whose keywords are all
/// in [`EVALUATED_KEYWORDS`] or [`HAND_CHECKED_KEYWORDS`], each with a value of the shape the validator reads.
/// Subschemas are judged when the validator reaches them.
fn supported(schema: &Value) -> bool {
    let Some(map) = schema.as_object() else {
        return false;
    };
    map.iter().all(|(key, value)| {
        let key = key.as_str();
        (EVALUATED_KEYWORDS.contains(&key) || HAND_CHECKED_KEYWORDS.contains(&key))
            && match key {
                "type" | "description" | "pattern" | "format" => value.is_string(),
                "properties" | "items" | "propertyNames" => value.is_object(),
                "additionalProperties" => value.is_boolean() || value.is_object(),
                "required" => value
                    .as_array()
                    .is_some_and(|r| r.iter().all(Value::is_string)),
                "enum" => value.is_array(),
                "minLength" | "maxLength" | "minItems" | "maxItems" | "maxProperties" => {
                    value.is_u64()
                }
                "minimum" | "maximum" => as_integer(value).is_some(),
                "default" => true,
                // A keyword added to a list above without a shape here fails closed.
                _ => false,
            }
    })
}

fn check_value(schema: &Value, value: &Value, pointer: &str, problems: &mut ArgProblems) -> Value {
    if !supported(schema) {
        problems.push(ArgProblem::new(pointer, UNSUPPORTED));
        return value.clone();
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        let names: Vec<String> = allowed
            .iter()
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect();
        problems.push(ArgProblem::new(
            pointer,
            format!("must be one of: {}", names.join(", ")),
        ));
        return value.clone();
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => match value.as_object() {
            Some(map) => Value::Object(check_object(schema, map, pointer, problems)),
            None => {
                problems.push(ArgProblem::new(pointer, "must be an object"));
                value.clone()
            }
        },
        Some("string") => {
            match value.as_str() {
                Some(s) => check_length(schema, s.chars().count(), pointer, problems, "characters"),
                None => problems.push(ArgProblem::new(pointer, "must be a string")),
            }
            value.clone()
        }
        Some("integer") => {
            check_integer(schema, value, pointer, problems);
            value.clone()
        }
        Some("boolean") => {
            if !value.is_boolean() {
                problems.push(ArgProblem::new(pointer, "must be true or false"));
            }
            value.clone()
        }
        Some("array") => match value.as_array() {
            Some(items) => {
                check_count(schema, items.len(), pointer, problems);
                let item_schema = schema.get("items");
                Value::Array(
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| match item_schema {
                            Some(s) => check_value(s, item, &format!("{pointer}/{i}"), problems),
                            None => item.clone(),
                        })
                        .collect(),
                )
            }
            None => {
                problems.push(ArgProblem::new(pointer, "must be an array"));
                value.clone()
            }
        },
        // A schema without a type, or with one this validator does not know, admits nothing (fails closed).
        _ => {
            problems.push(ArgProblem::new(pointer, UNSUPPORTED));
            value.clone()
        }
    }
}

/// The longest model-supplied key a pointer repeats in full (problem lines never echo long values, spec 16 §6.6).
pub const MAX_ECHOED_KEY_CHARS: usize = 64;

/// A key the schema does not name (unknown, or checked against an `additionalProperties` schema) as a problem
/// pointer repeats it: cut to [`MAX_ECHOED_KEY_CHARS`] characters plus `…`.
fn shorten_key(key: &str) -> String {
    match key.char_indices().nth(MAX_ECHOED_KEY_CHARS) {
        Some((cut, _)) => format!("{}…", &key[..cut]),
        None => key.to_owned(),
    }
}

fn check_object(
    schema: &Value,
    map: &Map<String, Value>,
    pointer: &str,
    problems: &mut ArgProblems,
) -> Map<String, Value> {
    let empty = Map::new();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let additional = schema.get("additionalProperties");
    let mut out = Map::new();
    for (key, value) in map {
        match (properties.get(key), additional) {
            (Some(prop), _) => {
                let child = pointer_child(pointer, key);
                out.insert(key.clone(), check_value(prop, value, &child, problems));
            }
            (None, Some(Value::Bool(false))) => problems.push(ArgProblem::new(
                &pointer_child(pointer, &shorten_key(key)),
                "is not a known property",
            )),
            // An `additionalProperties` schema (spec 16 §5.4.18 `env`) checks every extra value.
            (None, Some(extra @ Value::Object(_))) => {
                let child = pointer_child(pointer, &shorten_key(key));
                out.insert(key.clone(), check_value(extra, value, &child, problems));
            }
            // Absent or `true`: an open object (`every_schema_additional_properties_false` keeps them out of the
            // M2 catalog).
            (None, _) => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            if !map.contains_key(key) {
                problems.push(ArgProblem::new(&pointer_child(pointer, key), "is required"));
            }
        }
    }
    if let Some(max) = schema.get("maxProperties").and_then(Value::as_u64)
        && map.len() as u64 > max
    {
        problems.push(ArgProblem::new(
            pointer,
            format!("must have at most {max} properties"),
        ));
    }
    for (key, prop) in properties {
        if let Some(default) = prop.get("default")
            && !out.contains_key(key)
        {
            out.insert(key.clone(), default.clone());
        }
    }
    out
}

fn check_length(schema: &Value, len: usize, pointer: &str, problems: &mut ArgProblems, unit: &str) {
    let len = len as u64;
    if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
        && len < min
    {
        problems.push(ArgProblem::new(
            pointer,
            format!("must be at least {min} {unit} long"),
        ));
    }
    if let Some(max) = schema.get("maxLength").and_then(Value::as_u64)
        && len > max
    {
        problems.push(ArgProblem::new(
            pointer,
            format!("must be at most {max} {unit} long"),
        ));
    }
}

fn check_count(schema: &Value, len: usize, pointer: &str, problems: &mut ArgProblems) {
    let len = len as u64;
    if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
        && len < min
    {
        problems.push(ArgProblem::new(
            pointer,
            format!("must have at least {min} items"),
        ));
    }
    if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
        && len > max
    {
        problems.push(ArgProblem::new(
            pointer,
            format!("must have at most {max} items"),
        ));
    }
}

/// An integer value as `i128`, so `i64` and `u64` bounds compare without overflow.
fn as_integer(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
}

fn check_integer(schema: &Value, value: &Value, pointer: &str, problems: &mut ArgProblems) {
    let Some(n) = as_integer(value) else {
        problems.push(ArgProblem::new(pointer, "must be an integer"));
        return;
    };
    if let Some(min) = schema.get("minimum").and_then(as_integer)
        && n < min
    {
        problems.push(ArgProblem::new(pointer, format!("must be at least {min}")));
    }
    if let Some(max) = schema.get("maximum").and_then(as_integer)
        && n > max
    {
        problems.push(ArgProblem::new(pointer, format!("must be at most {max}")));
    }
}

/// Every subschema of `schema` with its RFC 6901 pointer inside the schema, the root first: the values of
/// `properties`, `items`, and an object-valued `additionalProperties` or `propertyNames`, recursively.
pub fn subschemas(schema: &Value) -> Vec<(String, &Value)> {
    let mut out = Vec::new();
    collect_subschemas(schema, String::new(), &mut out);
    out
}

fn collect_subschemas<'a>(schema: &'a Value, pointer: String, out: &mut Vec<(String, &'a Value)>) {
    out.push((pointer.clone(), schema));
    let Some(map) = schema.as_object() else {
        return;
    };
    if let Some(props) = map.get("properties").and_then(Value::as_object) {
        let base = pointer_child(&pointer, "properties");
        for (name, prop) in props {
            collect_subschemas(prop, pointer_child(&base, name), out);
        }
    }
    for key in ["items", "additionalProperties", "propertyNames"] {
        if let Some(sub) = map.get(key).filter(|v| v.is_object()) {
            collect_subschemas(sub, pointer_child(&pointer, key), out);
        }
    }
}

/// Every keyword used anywhere in `schema` (object keys at schema positions, not property names), sorted.
pub fn keywords_used(schema: &Value) -> Vec<String> {
    let mut out: Vec<String> = subschemas(schema)
        .into_iter()
        .filter_map(|(_, s)| s.as_object())
        .flat_map(|m| m.keys().cloned())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The pointers of the subschemas that [`validate`] cannot enforce (an unknown keyword or a value of the wrong
/// shape): an argument they cover fails closed. Empty for every catalog schema.
pub fn unsupported_subschemas(schema: &Value) -> Vec<String> {
    subschemas(schema)
        .into_iter()
        .filter(|(_, s)| !supported(s))
        .map(|(p, _)| p)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn pointers(e: &ArgProblems) -> Vec<&str> {
        e.problems.iter().map(|p| p.pointer.as_str()).collect()
    }

    fn schema() -> Value {
        json!({"type": "object", "additionalProperties": false, "required": ["s"], "maxProperties": 4,
        "properties": {
            "s": {"type": "string", "minLength": 2, "maxLength": 3},
            "n": {"type": "integer", "minimum": -1, "maximum": 5, "default": 0},
            "b": {"type": "boolean", "default": true},
            "e": {"type": "string", "enum": ["x", "y"]},
            "a": {"type": "array", "minItems": 1, "maxItems": 2, "items": {"type": "string", "maxLength": 1}},
            "o": {"type": "object", "properties": {"k/~": {"type": "integer"}}}
        }})
    }

    #[test]
    fn defaults_applied_and_valid_values_kept() {
        let out = validate(&schema(), &obj(json!({"s": "ab"}))).unwrap();
        assert_eq!(Value::Object(out), json!({"s": "ab", "n": 0, "b": true}));
        let out = validate(
            &schema(),
            &obj(json!({"s": "äöü", "n": -1, "e": "y", "a": ["z"]})),
        )
        .unwrap();
        assert_eq!(out["s"], "äöü");
        assert_eq!(out["n"], -1);
        assert_eq!(out["b"], true);
    }

    #[test]
    fn each_keyword_reports_its_pointer() {
        let cases = [
            (json!({}), vec!["/s"]),
            (json!({"s": "a"}), vec!["/s"]),
            (json!({"s": "abcd"}), vec!["/s"]),
            (json!({"s": 1}), vec!["/s"]),
            (json!({"s": "ab", "n": 6}), vec!["/n"]),
            (json!({"s": "ab", "n": -2}), vec!["/n"]),
            (json!({"s": "ab", "n": 1.5}), vec!["/n"]),
            (json!({"s": "ab", "n": 1.0}), vec!["/n"]),
            (json!({"s": "ab", "n": "1"}), vec!["/n"]),
            (json!({"s": "ab", "b": "yes"}), vec!["/b"]),
            (json!({"s": "ab", "e": "z"}), vec!["/e"]),
            (json!({"s": "ab", "a": []}), vec!["/a"]),
            (json!({"s": "ab", "a": ["a", "b", "c"]}), vec!["/a"]),
            (json!({"s": "ab", "a": ["ab"]}), vec!["/a/0"]),
            (json!({"s": "ab", "a": "x"}), vec!["/a"]),
            (json!({"s": "ab", "o": {"k/~": "x"}}), vec!["/o/k~1~0"]),
            (json!({"s": "ab", "o": 3}), vec!["/o"]),
            (json!({"s": "ab", "zz": 1}), vec!["/zz"]),
            (
                json!({"s": "ab", "n": 1, "b": true, "e": "x", "a": ["a"]}),
                vec![""],
            ),
        ];
        for (args, expected) in cases {
            let err = validate(&schema(), &obj(args.clone())).unwrap_err();
            assert_eq!(pointers(&err), expected, "{args}");
        }
    }

    #[test]
    fn open_objects_keep_unknown_keys_and_unknown_types_fail_closed() {
        let open = json!({"type": "object", "properties": {}});
        assert_eq!(validate(&open, &obj(json!({"x": 1}))).unwrap()["x"], 1);
        let odd = json!({"type": "object", "properties": {"v": {"type": "number"}, "w": {}}});
        let err = validate(&odd, &obj(json!({"v": 1, "w": 2}))).unwrap_err();
        assert_eq!(pointers(&err), ["/v", "/w"]);
        let untyped_items = json!({"type": "object", "properties": {"a": {"type": "array"}}});
        assert!(validate(&untyped_items, &obj(json!({"a": [1, "x"]}))).is_ok());
    }

    #[test]
    fn problem_messages_never_echo_values() {
        let secret = "s".repeat(500);
        let err =
            validate(&schema(), &obj(json!({"s": secret, "zz": secret.clone()}))).unwrap_err();
        for p in &err.problems {
            assert!(!p.problem.contains("sss"), "{}", p.problem);
        }
        let err = validate(&schema(), &obj(json!({"s": "ab", "e": "nope"}))).unwrap_err();
        assert_eq!(err.problems[0].problem, "must be one of: x, y");
    }

    #[test]
    fn keywords_used_walks_properties_and_items() {
        let used = keywords_used(&schema());
        for k in [
            "additionalProperties",
            "enum",
            "items",
            "maxItems",
            "maxProperties",
            "type",
        ] {
            assert!(used.iter().any(|u| u == k), "{k}");
        }
        assert!(!used.iter().any(|u| u == "s" || u == "k/~"));
        assert!(keywords_used(&json!(true)).is_empty());
        for k in WITHHELD_KEYWORDS {
            assert!(!k.is_empty());
        }
        // Object-valued additionalProperties and propertyNames are walked too.
        let env = json!({"type": "object", "propertyNames": {"pattern": "^A$"},
            "additionalProperties": {"type": "string", "format": "uuid"}});
        assert_eq!(
            keywords_used(&env),
            [
                "additionalProperties",
                "format",
                "pattern",
                "propertyNames",
                "type"
            ]
        );
        let pointers: Vec<_> = subschemas(&env).into_iter().map(|(p, _)| p).collect();
        assert_eq!(pointers, ["", "/additionalProperties", "/propertyNames"]);
    }

    #[test]
    fn every_listed_keyword_is_evaluated_or_hand_checked() {
        for k in ALLOWED_KEYWORDS.iter().chain(WITHHELD_KEYWORDS) {
            assert!(
                EVALUATED_KEYWORDS.contains(k) != HAND_CHECKED_KEYWORDS.contains(k),
                "{k}"
            );
        }
        for k in EVALUATED_KEYWORDS.iter().chain(HAND_CHECKED_KEYWORDS) {
            assert!(
                ALLOWED_KEYWORDS.contains(k) || WITHHELD_KEYWORDS.contains(k),
                "{k}"
            );
        }
        // Each listed keyword has a shape the validator reads (a keyword missing from `supported` fails closed).
        let samples = [
            ("additionalProperties", json!({"type": "string"})),
            ("default", json!(null)),
            ("description", json!("d")),
            ("enum", json!([1])),
            ("format", json!("uuid")),
            ("items", json!({"type": "string"})),
            ("maxItems", json!(1)),
            ("maxLength", json!(1)),
            ("maxProperties", json!(1)),
            ("maximum", json!(-1)),
            ("minItems", json!(0)),
            ("minLength", json!(0)),
            ("minimum", json!(u64::MAX)),
            ("pattern", json!("^a$")),
            ("properties", json!({})),
            ("propertyNames", json!({"pattern": "^a$"})),
            ("required", json!(["a"])),
            ("type", json!("string")),
        ];
        assert_eq!(
            samples.len(),
            EVALUATED_KEYWORDS.len() + HAND_CHECKED_KEYWORDS.len()
        );
        for (keyword, value) in samples {
            assert!(supported(&json!({keyword: value})), "{keyword}");
        }
    }

    #[test]
    fn unknown_keywords_and_malformed_values_fail_closed() {
        let bad = [
            json!({"type": "string", "oneOf": []}),
            json!({"type": "string", "$ref": "#/x"}),
            json!({"type": "string", "const": "x"}),
            json!({"type": "integer", "maximum": 1.5}),
            json!({"type": "integer", "minimum": "0"}),
            json!({"type": "integer", "exclusiveMaximum": 3}),
            json!({"type": "string", "maxLength": -1}),
            json!({"type": "string", "maxLength": 3.0}),
            json!({"type": "string", "minLength": "1"}),
            json!({"type": "array", "maxItems": "2"}),
            json!({"type": "array", "items": [{"type": "string"}]}),
            json!({"type": "string", "enum": "x"}),
            json!({"type": "string", "pattern": 1}),
            json!({"type": "object", "required": "k"}),
            json!({"type": "object", "required": [1]}),
            json!({"type": "object", "properties": []}),
            json!({"type": "object", "additionalProperties": 1}),
            json!({"type": "object", "propertyNames": "x"}),
            json!({"type": "object", "maxProperties": -1}),
            json!({"type": 3}),
            json!(true),
            json!("string"),
        ];
        for prop in bad {
            let schema =
                json!({"type": "object", "additionalProperties": false, "properties": {"v": prop}});
            let err = validate(&schema, &obj(json!({"v": 1}))).unwrap_err();
            assert_eq!(pointers(&err), ["/v"], "{prop}");
            assert_eq!(err.problems[0].problem, UNSUPPORTED, "{prop}");
            assert_eq!(unsupported_subschemas(&schema), ["/properties/v"], "{prop}");
        }
        // A root that is not a supported object schema admits no argument object, not even an empty one.
        for root in [
            json!({"type": "string"}),
            json!({"properties": {}}),
            json!({"type": "object", "anyOf": []}),
            json!([]),
        ] {
            let err = validate(&root, &Map::new()).unwrap_err();
            assert_eq!(pointers(&err), [""], "{root}");
            assert_eq!(err.problems[0].problem, UNSUPPORTED, "{root}");
        }
        assert!(unsupported_subschemas(&schema()).is_empty());
    }

    #[test]
    fn hand_checked_keywords_are_accepted_and_left_to_the_parser() {
        let schema = json!({"type": "object", "additionalProperties": false, "properties": {
            "line": {"type": "string", "pattern": "^[a-z]*$"},
            "id": {"type": "string", "format": "uuid"},
            "env": {"type": "object", "propertyNames": {"pattern": "^[A-Z]+$"},
                "additionalProperties": {"type": "string"}}
        }});
        assert!(unsupported_subschemas(&schema).is_empty());
        let args = json!({"line": "UPPER", "id": "not-a-uuid", "env": {"lower": "x"}});
        let out = validate(&schema, &obj(args.clone())).unwrap();
        assert_eq!(Value::Object(out), args);
    }

    #[test]
    fn additional_properties_schema_checks_each_extra_value() {
        let schema = json!({"type": "object", "additionalProperties": false, "properties": {
            "env": {"type": "object", "maxProperties": 2,
                "additionalProperties": {"type": "string", "maxLength": 3}}
        }});
        let out = validate(&schema, &obj(json!({"env": {"A": "x", "B": "yyy"}}))).unwrap();
        assert_eq!(out["env"], json!({"A": "x", "B": "yyy"}));
        let err = validate(&schema, &obj(json!({"env": {"A": 1, "B": "long"}}))).unwrap_err();
        assert_eq!(pointers(&err), ["/env/A", "/env/B"]);
        let err = validate(&schema, &obj(json!({"env": {"A": "", "B": "", "C": ""}}))).unwrap_err();
        assert_eq!(pointers(&err), ["/env"]);
        // An extra key is model-supplied: a long one is cut in the pointer, like an unknown key.
        let long = "k".repeat(500);
        let err = validate(&schema, &obj(json!({"env": {long: 1}}))).unwrap_err();
        assert_eq!(
            err.problems[0].pointer,
            format!("/env/{}…", "k".repeat(MAX_ECHOED_KEY_CHARS))
        );
    }

    #[test]
    fn long_unknown_keys_are_cut_in_pointers() {
        let long = "k".repeat(500);
        let err = validate(&schema(), &obj(json!({"s": "ab", long.clone(): 1}))).unwrap_err();
        let pointer = &err.problems[0].pointer;
        assert_eq!(pointer, &format!("/{}…", "k".repeat(MAX_ECHOED_KEY_CHARS)));
        let exact = "é".repeat(MAX_ECHOED_KEY_CHARS);
        let err = validate(&schema(), &obj(json!({"s": "ab", exact.clone(): 1}))).unwrap_err();
        assert_eq!(err.problems[0].pointer, format!("/{exact}"));
    }

    #[test]
    fn pointer_escaping() {
        assert_eq!(pointer_child("", "a"), "/a");
        assert_eq!(pointer_child("/x", "a/b~c"), "/x/a~1b~0c");
    }
}
