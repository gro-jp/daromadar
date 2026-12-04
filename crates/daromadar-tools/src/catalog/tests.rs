//! Catalog tests (spec 16 Tests: Catalog; Dispatch vocabulary and registry, descriptor part).

use super::*;
use crate::parse::args_fields;
use crate::schemas::{
    ALLOWED_KEYWORDS, HAND_CHECKED_KEYWORDS, WITHHELD_KEYWORDS, keywords_used, subschemas,
    unsupported_subschemas,
};
use serde_json::Value;

/// The default catalog's digest (spec 16 §5.1). Regenerated with every change of the M2 catalog, its schemas,
/// titles, descriptions or annotations, together with `testdata/tools_list.json` and a line in spec 16 §5.3.
const CATALOG_DIGEST_DEFAULT: &str =
    "b7d71d070b6d2671a384f1bb71b679e4cfc808368b16e1f03402c9d19d592d85";

/// The M2 rows of spec 16 §5.2: name, class, Cedar action, RO/D/I/OW. The unit tests always compile the dev row
/// (`cfg(any(test, feature = "dev-tools"))`), so it is always in the table.
fn table() -> Vec<(&'static str, ToolClass, &'static str, [bool; 4])> {
    vec![
        (
            "ask_user",
            ToolClass::Read,
            "interact",
            [false, false, false, false],
        ),
        (
            "notify_user",
            ToolClass::IdempotentWrite,
            "interact",
            [false, false, true, false],
        ),
        (
            "artifact_read",
            ToolClass::Read,
            "artifact_read",
            [true, false, true, false],
        ),
        (
            "dev_effect_append",
            ToolClass::Effect,
            "dev_effect",
            [false, true, false, false],
        ),
    ]
}

fn all_rows_cfg() -> ToolsConfig {
    ToolsConfig {
        dev_tools: true,
        ..ToolsConfig::default()
    }
}

fn schema_of(spec: &ToolSpec) -> Value {
    serde_json::from_str(spec.input_schema).unwrap()
}

fn object_schemas(schema: &Value, out: &mut Vec<Value>) {
    if schema.get("type").and_then(Value::as_str) == Some("object") {
        out.push(schema.clone());
    }
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for p in props.values() {
            object_schemas(p, out);
        }
    }
    if let Some(items) = schema.get("items") {
        object_schemas(items, out);
    }
}

#[test]
fn catalog_has_30_tools_in_table_order() {
    // The count follows each milestone's catalogue (spec 16 §5.2, §5.3): 3 at M2, 4 with the dev tool.
    let names: Vec<_> = ToolCatalog::build(&ToolsConfig::default())
        .iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["ask_user", "notify_user", "artifact_read"]);
    let all: Vec<_> = ToolCatalog::build(&all_rows_cfg())
        .iter()
        .map(|s| s.name)
        .collect();
    let expected: Vec<_> = table().into_iter().map(|r| r.0).collect();
    assert_eq!(all, expected);
    assert_eq!(all.len(), 4);
}

#[test]
fn names_match_pattern_and_length() {
    for spec in ROWS {
        let name = spec.name.as_bytes();
        assert!(!name.is_empty() && name.len() <= 41, "{}", spec.name);
        assert!(name[0].is_ascii_lowercase(), "{}", spec.name);
        assert!(
            name.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_'),
            "{}",
            spec.name
        );
        assert!(format!("mcp__daromadar__{}", spec.name).len() <= 64);
    }
}

#[test]
fn every_tool_has_four_explicit_annotations() {
    let list = tools_list_json(&ToolCatalog::build(&all_rows_cfg()).descriptors());
    for tool in list.as_array().unwrap() {
        let annotations = tool["annotations"].as_object().unwrap();
        let mut keys: Vec<_> = annotations.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
                "readOnlyHint"
            ]
        );
        assert!(annotations.values().all(Value::is_boolean), "{tool}");
    }
}

#[test]
fn annotations_match_table() {
    let catalog = ToolCatalog::build(&all_rows_cfg());
    for (name, _, _, [ro, d, i, ow]) in table() {
        let a = catalog.get(name).unwrap().annotations;
        assert_eq!(
            (a.read_only, a.destructive, a.idempotent, a.open_world),
            (ro, d, i, ow),
            "{name}"
        );
    }
}

#[test]
fn classes_and_actions_match_table() {
    let catalog = ToolCatalog::build(&all_rows_cfg());
    for (name, class, action, _) in table() {
        let spec = catalog.get(name).unwrap();
        assert_eq!(spec.class, ClassRule::Fixed(class), "{name}");
        assert_eq!(spec.action, ActionRule::Fixed(action), "{name}");
        assert_eq!(spec.latency, Latency::Fast, "{name}");
        assert!(spec.spill_fields.is_empty(), "{name}");
    }
}

#[test]
fn class_and_action_rules_resolve() {
    assert_eq!(
        ClassRule::Fixed(ToolClass::Effect).resolve(None),
        Some(ToolClass::Effect)
    );
    assert_eq!(
        ActionRule::Fixed("interact").resolve(Some(HttpMethod::Post)),
        Some("interact")
    );
    assert_eq!(ClassRule::ByHttpMethod.resolve(None), None);
    assert_eq!(ActionRule::ByHttpMethod.resolve(None), None);
    for m in HttpMethod::ALL {
        let (class, action) = if m.is_read() {
            (ToolClass::Read, "http_get")
        } else {
            (ToolClass::Effect, "http_mutate")
        };
        assert_eq!(ClassRule::ByHttpMethod.resolve(Some(m)), Some(class));
        assert_eq!(ActionRule::ByHttpMethod.resolve(Some(m)), Some(action));
    }
}

#[test]
fn every_schema_parses_and_uses_allowed_keywords() {
    for spec in ROWS {
        let schema = schema_of(spec);
        assert_eq!(schema["type"], "object", "{}", spec.name);
        for keyword in keywords_used(&schema) {
            assert!(
                ALLOWED_KEYWORDS.contains(&keyword.as_str()),
                "{}: {keyword}",
                spec.name
            );
            // The M2 cautious side of PR-16-08 (spec 16 §5.3, decision 68).
            assert!(
                !WITHHELD_KEYWORDS.contains(&keyword.as_str()),
                "{}: {keyword}",
                spec.name
            );
        }
        // No macro left unexpanded (spec 16 §5.4).
        for token in ["HANDLE", "REF", "WPATH", "INCLUDE_SNAPSHOT", "ELEMENT"] {
            assert!(!spec.input_schema.contains(token), "{}: {token}", spec.name);
        }
        // The validator enforces every part of the schema; nothing fails closed on a well-formed call.
        assert!(
            unsupported_subschemas(&schema).is_empty(),
            "{}: {:?}",
            spec.name,
            unsupported_subschemas(&schema)
        );
    }
}

#[test]
fn every_schema_additional_properties_false() {
    for spec in ROWS {
        let mut objects = Vec::new();
        object_schemas(&schema_of(spec), &mut objects);
        assert!(!objects.is_empty());
        for object in objects {
            assert_eq!(
                object["additionalProperties"], false,
                "{}: {object}",
                spec.name
            );
        }
    }
}

#[test]
fn schema_required_subset_of_properties() {
    for spec in ROWS {
        let schema = schema_of(spec);
        let props = schema["properties"].as_object().unwrap();
        for required in schema["required"].as_array().unwrap() {
            assert!(
                props.contains_key(required.as_str().unwrap()),
                "{}: {required}",
                spec.name
            );
        }
    }
}

#[test]
fn schema_fields_equal_serde_fields() {
    for spec in ROWS {
        let schema = schema_of(spec);
        let mut props: Vec<_> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        props.sort();
        let fields = args_fields(spec.name).unwrap();
        assert_eq!(props, fields, "{}", spec.name);
    }
    assert_eq!(args_fields("memory_recall"), None);
}

#[test]
fn forbidden_playwright_tools_never_listed() {
    let forbidden = [
        "browser_evaluate",
        "browser_run_code_unsafe",
        "browser_file_upload",
        "browser_drag",
        "browser_drop",
        "browser_handle_dialog",
        "browser_console_messages",
        "browser_network_request",
        "browser_network_requests",
    ];
    for cfg in [ToolsConfig::default(), all_rows_cfg()] {
        for spec in ToolCatalog::build(&cfg).iter() {
            assert!(!forbidden.contains(&spec.name), "{}", spec.name);
        }
    }
}

#[test]
fn descriptors_match_catalog_order_and_annotations() {
    let catalog = ToolCatalog::build(&all_rows_cfg());
    let descriptors = catalog.descriptors();
    assert_eq!(descriptors.len(), catalog.len());
    for (d, spec) in descriptors.iter().zip(catalog.iter()) {
        assert_eq!(d.name, spec.name);
        assert_eq!(d.title, spec.title);
        assert_eq!(d.description, spec.description);
        assert_eq!(d.input_schema, schema_of(spec));
        let a = spec.annotations;
        assert_eq!(
            (
                d.annotations.read_only,
                d.annotations.destructive,
                d.annotations.idempotent,
                d.annotations.open_world
            ),
            (a.read_only, a.destructive, a.idempotent, a.open_world)
        );
        assert_eq!(d.latency, ToolLatency::Fast);
        assert!(!d.is_slow());
    }
}

#[test]
fn dev_effect_append_absent_without_dev_flag() {
    let default = ToolCatalog::build(&ToolsConfig::default());
    assert!(default.get("dev_effect_append").is_none());
    assert!(
        !default
            .descriptors()
            .iter()
            .any(|d| d.name == "dev_effect_append")
    );
    // Present when the build has the row (always in unit tests) and the config turns it on; the doctest on
    // `ToolCatalog::build` checks the build without the feature.
    let flagged = ToolCatalog::build(&all_rows_cfg());
    assert!(flagged.get("dev_effect_append").is_some());
    assert!(
        flagged
            .descriptors()
            .iter()
            .any(|d| d.name == "dev_effect_append")
    );
}

#[test]
fn expected_tools_equal_descriptor_names() {
    let descriptors = ToolCatalog::build(&all_rows_cfg()).descriptors();
    let names: Vec<String> = descriptors.iter().map(|d| d.name.clone()).collect();
    assert_eq!(expected_tools(&descriptors), names);
}

#[test]
fn catalog_digest_golden_default_config() {
    let digest = catalog_digest(&ToolCatalog::build(&ToolsConfig::default()).descriptors());
    assert_eq!(crate::digest::to_hex(&digest), CATALOG_DIGEST_DEFAULT);
}

#[test]
fn catalog_digest_changes_with_group_toggle_and_annotation() {
    let base = ToolCatalog::build(&ToolsConfig::default()).descriptors();
    let d0 = catalog_digest(&base);
    assert_eq!(catalog_digest(&base), d0, "deterministic");
    // The dev group toggle changes the list, and so the digest.
    let flagged = catalog_digest(&ToolCatalog::build(&all_rows_cfg()).descriptors());
    assert_ne!(flagged, d0);
    // Groups the M2 catalog does not have change nothing.
    let no_browser = ToolsConfig {
        browser: false,
        workspace: false,
        ..ToolsConfig::default()
    };
    assert_eq!(
        catalog_digest(&ToolCatalog::build(&no_browser).descriptors()),
        d0
    );
    // Every model-visible field of a descriptor moves the digest.
    type Mutation = Box<dyn Fn(&mut ToolDescriptor)>;
    let mutations: Vec<Mutation> = vec![
        Box::new(|d| d.annotations.read_only = !d.annotations.read_only),
        Box::new(|d| d.annotations.destructive = !d.annotations.destructive),
        Box::new(|d| d.annotations.idempotent = !d.annotations.idempotent),
        Box::new(|d| d.annotations.open_world = !d.annotations.open_world),
        Box::new(|d| d.name.push('x')),
        Box::new(|d| d.title.push('x')),
        Box::new(|d| d.description.push('x')),
        Box::new(|d| d.input_schema["additionalProperties"] = Value::Bool(true)),
    ];
    for (i, mutate) in mutations.iter().enumerate() {
        let mut changed = base.clone();
        mutate(&mut changed[1]);
        assert_ne!(catalog_digest(&changed), d0, "mutation {i}");
    }
    let mut reordered = base.clone();
    reordered.swap(0, 1);
    assert_ne!(catalog_digest(&reordered), d0);
    // Latency is not on the wire and not in the digest.
    let mut slow = base;
    slow[0].latency = ToolLatency::Slow;
    assert_eq!(catalog_digest(&slow), d0);
}

#[test]
fn tools_list_json_golden() {
    let actual = serde_json::to_string(&tools_list_json(
        &ToolCatalog::build(&ToolsConfig::default()).descriptors(),
    ))
    .unwrap();
    let golden = include_str!("../../testdata/tools_list.json");
    assert_eq!(
        actual, golden,
        "regenerate testdata/tools_list.json from this output"
    );
    for (i, tool) in serde_json::from_str::<Value>(golden)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let mut keys: Vec<_> = tool
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["annotations", "description", "inputSchema", "name", "title"],
            "tool {i}"
        );
    }
    assert!(!golden.contains("\"format\"") && !golden.contains("propertyNames"));
}

#[test]
fn unparsable_schema_fails_closed() {
    static BROKEN: ToolSpec = ToolSpec {
        name: "broken",
        title: "Broken",
        description: "A spec whose schema text is not JSON.",
        input_schema: "{not json",
        class: ClassRule::Fixed(ToolClass::Read),
        action: ActionRule::Fixed("interact"),
        annotations: Annotations {
            read_only: true,
            destructive: false,
            idempotent: true,
            open_world: false,
        },
        latency: Latency::Slow,
        group: ToolGroup::Browser,
        spill_fields: &[],
    };
    let d = descriptor(&BROKEN);
    assert_eq!(d.input_schema["maxProperties"], 0);
    assert_eq!(d.latency, ToolLatency::Slow);
    let empty = serde_json::Map::new();
    assert!(crate::schemas::validate(&d.input_schema, &empty).is_ok());
    let mut one = serde_json::Map::new();
    one.insert("x".into(), Value::Null);
    assert!(crate::schemas::validate(&d.input_schema, &one).is_err());
}

#[test]
fn groups_follow_config() {
    let cfg = ToolsConfig::default();
    for g in [
        ToolGroup::Memory,
        ToolGroup::Vault,
        ToolGroup::Http,
        ToolGroup::Browser,
        ToolGroup::Workspace,
        ToolGroup::Schedule,
        ToolGroup::Interact,
        ToolGroup::Artifact,
    ] {
        assert!(g.enabled(&cfg), "{g:?}");
    }
    assert!(!ToolGroup::Dev.enabled(&cfg) && ToolGroup::Dev.enabled(&all_rows_cfg()));
    let off = ToolsConfig {
        browser: false,
        workspace: false,
        ..ToolsConfig::default()
    };
    assert!(!ToolGroup::Browser.enabled(&off) && !ToolGroup::Workspace.enabled(&off));
    let catalog = ToolCatalog::build(&off);
    assert!(!catalog.is_empty());
    assert_eq!(catalog.len(), 3);
}

/// Every use of a keyword the validator accepts but does not evaluate (`schemas::HAND_CHECKED_KEYWORDS`:
/// `format`, `pattern`, `propertyNames`), as tool, subschema pointer and keyword. Each is checked by hand in
/// `parse` and proved by the tool's invalid fixtures (`testdata/args/<tool>/invalid/`).
const HAND_CHECKED: &[(&str, &str, &str)] = &[("dev_effect_append", "/properties/line", "pattern")];

#[test]
fn every_hand_checked_keyword_has_a_hand_check() {
    let mut found = Vec::new();
    for spec in ROWS {
        let schema = schema_of(spec);
        for (pointer, sub) in subschemas(&schema) {
            for keyword in HAND_CHECKED_KEYWORDS {
                if sub.get(*keyword).is_some() {
                    found.push((spec.name, pointer.clone(), *keyword));
                }
            }
        }
    }
    let expected: Vec<_> = HAND_CHECKED
        .iter()
        .map(|&(tool, pointer, keyword)| (tool, pointer.to_owned(), keyword))
        .collect();
    assert_eq!(
        found, expected,
        "add each check to parse, its case to testdata/args and its row to HAND_CHECKED"
    );
}
