//! Parser tests: the fixture arguments of every catalog tool (spec 16 Tests: Catalog
//! `per_tool_valid_and_invalid_fixture_args`) and the typed arguments.

use super::*;
use crate::catalog::{self, ROWS};
use crate::test_util::parse_env;
use serde_json::json;
use std::path::Path;

fn spec(name: &str) -> &'static ToolSpec {
    ROWS.iter().copied().find(|s| s.name == name).unwrap()
}

fn args(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn parse(name: &str, v: Value) -> Result<ParsedCall, ParseFailure> {
    parse_catalog_call(spec(name), &args(v), &parse_env())
}

fn pointers(f: ParseFailure) -> Vec<String> {
    match f {
        ParseFailure::Invalid(p) => p.problems.into_iter().map(|p| p.pointer).collect(),
        ParseFailure::UnknownTool => vec!["<unknown tool>".into()],
    }
}

fn fixture_files(dir: &Path) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            let text = std::fs::read_to_string(&path).unwrap();
            let value: Value =
                serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            out.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                value,
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn per_tool_valid_and_invalid_fixture_args() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/args");
    for spec in ROWS {
        let dir = root.join(spec.name);
        let valid = fixture_files(&dir.join("valid"));
        let invalid = fixture_files(&dir.join("invalid"));
        assert!(
            !valid.is_empty() && !invalid.is_empty(),
            "{}: fixtures missing",
            spec.name
        );
        for (file, fixture) in valid {
            let call = parse_catalog_call(spec, &args(fixture["args"].clone()), &parse_env())
                .unwrap_or_else(|e| panic!("{}/valid/{file}: {e:?}", spec.name));
            assert_eq!(
                call.normalized, fixture["normalized"],
                "{}/valid/{file}",
                spec.name
            );
            assert_eq!(call.tool.name, spec.name);
        }
        for (file, fixture) in invalid {
            let err = parse_catalog_call(spec, &args(fixture["args"].clone()), &parse_env())
                .expect_err(&format!("{}/invalid/{file} parsed", spec.name));
            let expected: Vec<String> = fixture["pointers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(pointers(err), expected, "{}/invalid/{file}", spec.name);
        }
    }
}

#[test]
fn typed_args_carry_the_values_and_defaults() {
    let call = parse(
        "ask_user",
        json!({"question": "Go?", "options": ["yes", "no"]}),
    )
    .unwrap();
    assert_eq!((call.class, call.action), (ToolClass::Read, "interact"));
    assert_eq!(
        call.args,
        TypedArgs::AskUser(AskUserArgs {
            question: "Go?".into(),
            options: Some(vec!["yes".into(), "no".into()]),
            allow_free_text: true,
        })
    );
    let call = parse("notify_user", json!({"message": "done"})).unwrap();
    assert_eq!(call.class, ToolClass::IdempotentWrite);
    assert_eq!(
        call.args,
        TypedArgs::NotifyUser(NotifyUserArgs {
            message: "done".into(),
            title: None,
            level: NoticeLevel::Info,
        })
    );
    let id = "0190F3A2-7B1C-7DEF-8000-0123456789AB";
    let call = parse("artifact_read", json!({"artifact_id": id, "search": "x"})).unwrap();
    let TypedArgs::ArtifactRead(a) = &call.args else {
        panic!("wrong variant");
    };
    assert_eq!(a.artifact_id.to_string(), id.to_ascii_lowercase());
    assert_eq!(
        (a.offset, a.limit, a.search.as_deref()),
        (0, 20_000, Some("x"))
    );
    assert_eq!(call.normalized["artifact_id"], id.to_ascii_lowercase());
}

#[cfg(feature = "dev-tools")]
#[test]
fn dev_effect_append_parses_with_hold() {
    let call = parse(
        "dev_effect_append",
        json!({"line": "hello", "hold_ms": 20000}),
    )
    .unwrap();
    assert_eq!((call.class, call.action), (ToolClass::Effect, "dev_effect"));
    assert_eq!(
        call.args,
        TypedArgs::DevEffectAppend(DevEffectAppendArgs {
            line: "hello".into(),
            hold_ms: 20_000,
        })
    );
    for bad in ["a\nb", "a\rb", "a\tb"] {
        assert_eq!(
            pointers(parse("dev_effect_append", json!({"line": bad})).unwrap_err()),
            ["/line"]
        );
    }
}

#[test]
fn unknown_spec_and_broken_schema() {
    static OTHER: ToolSpec = ToolSpec {
        name: "memory_recall",
        title: "Recall",
        description: "Not built at M2.",
        input_schema: "{",
        class: catalog::ClassRule::Fixed(ToolClass::Read),
        action: catalog::ActionRule::Fixed("memory_read"),
        annotations: catalog::Annotations {
            read_only: true,
            destructive: false,
            idempotent: true,
            open_world: false,
        },
        latency: catalog::Latency::Fast,
        group: catalog::ToolGroup::Memory,
        spill_fields: &[],
    };
    assert_eq!(
        parse_catalog_call(&OTHER, &Map::new(), &parse_env()).unwrap_err(),
        ParseFailure::UnknownTool
    );
    let err = typed_args::<AskUserArgs>(&OTHER, &Map::new(), |_| Ok(())).unwrap_err();
    assert_eq!(err.problems[0].problem, "the tool's schema is unavailable");
    // A schema that admits what the struct does not read is caught, not panicked on.
    let err =
        typed_args::<AskUserArgs>(spec("notify_user"), &args(json!({"message": "m"})), |_| {
            Ok(())
        })
        .unwrap_err();
    assert_eq!(
        err.problems[0].problem,
        "the arguments do not match the tool's schema"
    );
    // A tool check runs after the schema and may refuse.
    let err =
        typed_args::<NotifyUserArgs>(spec("notify_user"), &args(json!({"message": "m"})), |_| {
            Err(ArgProblems::one("/message", "no"))
        })
        .unwrap_err();
    assert_eq!(err.problems[0].pointer, "/message");
}

#[test]
fn resolve_call_needs_a_method_for_http_rules() {
    static HTTP_LIKE: ToolSpec = ToolSpec {
        name: "http_request",
        title: "HTTP",
        description: "Rules by method.",
        input_schema: "{}",
        class: catalog::ClassRule::ByHttpMethod,
        action: catalog::ActionRule::ByHttpMethod,
        annotations: catalog::Annotations {
            read_only: false,
            destructive: true,
            idempotent: false,
            open_world: true,
        },
        latency: catalog::Latency::Slow,
        group: catalog::ToolGroup::Http,
        spill_fields: &["body"],
    };
    let typed = TypedArgs::NotifyUser(NotifyUserArgs {
        message: "m".into(),
        title: None,
        level: NoticeLevel::Info,
    });
    let err = resolve_call(&HTTP_LIKE, typed.clone(), Map::new(), None).unwrap_err();
    assert_eq!(err.problems[0].pointer, "/method");
    let call = resolve_call(&HTTP_LIKE, typed, Map::new(), Some(crate::HttpMethod::Head)).unwrap();
    assert_eq!((call.class, call.action), (ToolClass::Read, "http_get"));
}

#[test]
fn arg_problems_are_capped() {
    let mut p = ArgProblems::default();
    for i in 0..30 {
        p.push(ArgProblem::new(&format!("/{i}"), "x"));
    }
    assert_eq!(p.len(), ArgProblems::MAX);
    assert_eq!(ArgProblems::one("/a", "b").len(), 1);
    // 25 unknown properties produce 20 problems.
    let many: Map<String, Value> = (0..25).map(|i| (format!("k{i:02}"), Value::Null)).collect();
    let mut with_question = many;
    with_question.insert("question".into(), "q".into());
    let err = parse_catalog_call(spec("ask_user"), &with_question, &parse_env()).unwrap_err();
    assert_eq!(pointers(err).len(), ArgProblems::MAX);
}

#[test]
fn rfc3339_normalisation() {
    let (ms, text) = normalize_rfc3339("2026-12-04T09:30:00.123456+09:00").unwrap();
    assert_eq!(text, "2026-12-04T00:30:00.123Z");
    assert_eq!(
        normalize_rfc3339("2026-12-04T00:30:00.123Z").unwrap(),
        (ms, text.clone())
    );
    assert_eq!(
        normalize_rfc3339("2026-12-03T19:30:00.123-05:00").unwrap(),
        (ms, text)
    );
    for bad in [
        "",
        "2026-12-04",
        "2026-12-04T00:30:00",
        "yesterday",
        "2026-13-01T00:00:00Z",
    ] {
        assert!(normalize_rfc3339(bad).is_err(), "{bad:?}");
    }
}
