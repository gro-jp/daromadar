//! SEC-APR-07 (spec 14 §10, INV-08): approval resolution and administration are human-only interfaces (spec 16
//! §5.2, spec 09); no tool reaches them.

use crate::catalog::{ActionRule, ClassRule, ROWS, ToolCatalog};
use crate::config::ToolsConfig;
use crate::schemas::keywords_used;
use serde_json::Value;

/// The Cedar actions of spec 07 §4.2 that tools may carry. None of them decides an approval or writes a grant,
/// a policy, routing, a skill or a vault entry.
const TOOL_ACTIONS: &[&str] = &[
    "artifact_read",
    "browser_interact",
    "browser_read",
    "browser_secret_fill",
    "dev_effect",
    "http_get",
    "http_mutate",
    "interact",
    "memory_read",
    "memory_write",
    "schedule_manage",
    "schedule_read",
    "vault_list",
    "workspace_exec",
    "workspace_read",
    "workspace_write",
];

/// Words that would mark a tool, action or argument as administrative.
const ADMIN_WORDS: &[&str] = &[
    "approv",
    "decid",
    "decision",
    "grant",
    "policy",
    "routing",
    "skill",
    "unseal",
    "seal",
    "rekey",
    "secret_set",
    "vault_write",
    "vault_put",
    "vault_set",
    "vault_delete",
    "token",
    "terms",
];

fn property_names(schema: &Value, out: &mut Vec<String>) {
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (name, prop) in props {
            out.push(name.clone());
            property_names(prop, out);
        }
    }
    if let Some(items) = schema.get("items") {
        property_names(items, out);
    }
}

#[test]
fn sec_apr_07_no_tool_resolves_approvals() {
    let all = ToolsConfig {
        dev_tools: true,
        ..ToolsConfig::default()
    };
    let listed: Vec<_> = ToolCatalog::build(&all).iter().map(|s| s.name).collect();
    assert_eq!(
        listed,
        ROWS.iter().map(|s| s.name).collect::<Vec<_>>(),
        "every row is checked"
    );
    for spec in ROWS {
        let name = spec.name;
        for word in ADMIN_WORDS {
            assert!(!name.contains(word), "{name} looks administrative ({word})");
        }
        match spec.action {
            ActionRule::Fixed(action) => {
                assert!(TOOL_ACTIONS.contains(&action), "{name}: action {action}");
                for word in ADMIN_WORDS {
                    assert!(!action.contains(word), "{name}: action {action}");
                }
            }
            ActionRule::ByHttpMethod => assert_eq!(spec.class, ClassRule::ByHttpMethod, "{name}"),
        }
        let schema: Value = serde_json::from_str(spec.input_schema).unwrap();
        assert!(keywords_used(&schema).iter().all(|k| k != "$ref"), "{name}");
        let mut props = Vec::new();
        property_names(&schema, &mut props);
        for prop in props {
            for word in [
                "approval", "grant", "decision", "policy", "routing", "skill",
            ] {
                assert!(!prop.contains(word), "{name}: argument {prop}");
            }
        }
    }
    // The services a handler can reach hold no approval, grant, policy, routing, skill or vault-write port: the
    // struct is matched exhaustively, so adding a field breaks this test and forces a look.
    let (services, _) = crate::test_util::services();
    let crate::services::ToolServices {
        interaction: _,
        artifacts: _,
        cfg: _,
    } = &*services;
}
