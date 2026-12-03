//! PR-16-08's schema tools: the input schemas that spec 16 §5.4 publishes, offered under names of their own, so that
//! one short turn shows whether Claude takes every one of them before M2 builds the real catalog (spec 11 §3.2,
//! decision 59).
//!
//! The schemas are a copy of spec 16 §5.4 with its macros expanded (`xtask/testdata/probes-schemas/`); a test reads
//! the spec and fails when the copy differs. Each tool is named [`SCHEMA_TOOL_PREFIX`] + the published name, so
//! that nobody takes it for a real tool, has all four annotations explicit and read-only (T F T F), does nothing,
//! and returns [`SCHEMA_TOOL_TEXT`] whatever its arguments are. The server offers them only while
//! [`super::ServerControls::schema_tools`] is set, which `probes run` does for PR-16-08's variant alone: every other
//! probe, and the goldens, see the four normal tools.

use std::sync::{Arc, LazyLock};

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde::Deserialize;

/// The prefix of every schema tool's name (`probe_schema_workspace_exec`).
pub const SCHEMA_TOOL_PREFIX: &str = "probe_schema_";

/// The one text every schema tool returns.
pub const SCHEMA_TOOL_TEXT: &str = "schema probe: nothing was done";

/// The copy of spec 16 §5.4, compiled in.
const SCHEMAS: &str = include_str!("../../../testdata/probes-schemas/spec-16-tool-schemas.json");

/// One published tool of the copy.
#[derive(Debug, Clone, Deserialize)]
struct Published {
    /// The name spec 16 gives the tool.
    name: String,
    /// Its input schema.
    #[serde(rename = "inputSchema")]
    input_schema: JsonObject,
}

/// The published tools of spec 16 §5.4, in spec order: the name as the spec writes it, and the input schema.
///
/// # Errors
///
/// Fails when the compiled-in copy is not a JSON array of `{name, inputSchema}` objects.
pub fn published() -> anyhow::Result<Vec<(String, JsonObject)>> {
    let tools: Vec<Published> = serde_json::from_str(SCHEMAS)
        .map_err(|e| anyhow::anyhow!("the copy of the spec 16 §5.4 schemas does not parse: {e}"))?;
    Ok(tools
        .into_iter()
        .map(|t| (t.name, t.input_schema))
        .collect())
}

/// The names of the schema tools, in spec order (empty when the copy does not parse, which a test rules out). The
/// copy is parsed once.
pub fn schema_tool_names() -> Vec<String> {
    static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
        published()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| format!("{SCHEMA_TOOL_PREFIX}{name}"))
            .collect()
    });
    NAMES.clone()
}

/// Whether `tool` (a bare name) is a schema tool.
pub fn is_schema_tool(tool: &str) -> bool {
    tool.starts_with(SCHEMA_TOOL_PREFIX)
}

/// The rmcp descriptors of the schema tools, in spec order.
///
/// # Errors
///
/// Fails when the copy does not parse.
pub fn descriptors() -> anyhow::Result<Vec<Tool>> {
    Ok(published()?
        .into_iter()
        .map(|(name, schema)| {
            let mut tool = Tool::new(
                format!("{SCHEMA_TOOL_PREFIX}{name}"),
                format!(
                    "Probe copy of the published input schema of {name}. Does nothing and returns a fixed text."
                ),
                Arc::new(schema),
            );
            tool.title = Some(format!("Schema probe {name}"));
            tool.annotations = Some(ToolAnnotations::from_raw(
                None,
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            ));
            tool
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use regex::Regex;
    use serde_json::Value;

    use super::*;

    /// Spec 16, compiled in (no file I/O in the fast tier).
    const SPEC_16: &str = include_str!("../../../../specs/16-MCP-SERVER-AND-TOOLS.md");

    /// The schemas of spec 16 §5.4 as the spec writes them, macros expanded, read from the spec itself.
    fn from_the_spec() -> Vec<(String, Value)> {
        let spec = SPEC_16;
        let start = spec.find("### 5.4 Tool definitions").unwrap();
        let end = spec[start..].find("## 6. Result format").unwrap() + start;
        let section = &spec[start..end];
        let macros: Vec<(String, String)> = Regex::new(r"(?m)^- `([A-Z_]+)` = `(.*)`")
            .unwrap()
            .captures_iter(section)
            .map(|c| (c[1].to_owned(), c[2].to_owned()))
            .collect();
        assert_eq!(
            macros.len(),
            5,
            "HANDLE, REF, WPATH, INCLUDE_SNAPSHOT, ELEMENT"
        );
        let tool = Regex::new(r"(?ms)^#### 5\.4\.\d+ `([a-z_]+)`.*?```json\n(.*?)```").unwrap();
        tool.captures_iter(section)
            .map(|c| {
                let mut text = c[2].to_owned();
                for (name, value) in &macros {
                    // A string macro stands inside quotes, an object macro after a colon.
                    text = text.replace(
                        &format!("\"{name}\""),
                        &Value::String(value.clone()).to_string(),
                    );
                    for end in [",", "}"] {
                        text = text.replace(&format!(":{name}{end}"), &format!(":{value}{end}"));
                    }
                }
                let schema: Value = serde_json::from_str(&text)
                    .unwrap_or_else(|e| panic!("{}: {e}\n{text}", &c[1]));
                (c[1].to_owned(), schema)
            })
            .collect()
    }

    #[test]
    fn the_copy_is_every_schema_that_spec_16_publishes() {
        let copy: Vec<(String, Value)> = published()
            .unwrap()
            .into_iter()
            .map(|(name, schema)| (name, Value::Object(schema)))
            .collect();
        let spec = from_the_spec();
        assert_eq!(spec.len(), 31, "§5.4.1 to §5.4.31");
        assert_eq!(copy, spec);
        let text = SCHEMAS.to_owned();
        for name in ["HANDLE", "REF", "WPATH", "INCLUDE_SNAPSHOT", "ELEMENT"] {
            assert!(
                !text.contains(&format!("\"{name}\"")) && !text.contains(&format!(":{name}")),
                "{name}"
            );
        }
        assert!(text.contains("\"propertyNames\"") && text.contains("\"format\""));
    }

    #[test]
    fn every_schema_tool_is_prefixed_read_only_and_short_enough() {
        let tools = descriptors().unwrap();
        assert_eq!(tools.len(), schema_tool_names().len());
        let name = Regex::new(r"^[a-z][a-z0-9_]{0,63}$").unwrap();
        for tool in &tools {
            assert!(is_schema_tool(&tool.name), "{}", tool.name);
            assert!(name.is_match(&tool.name), "{}", tool.name);
            let wire = serde_json::to_value(tool).unwrap();
            assert_eq!(
                wire["annotations"],
                serde_json::json!({"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
                "{}",
                tool.name
            );
            assert_eq!(
                wire["inputSchema"]["additionalProperties"], false,
                "{}",
                tool.name
            );
        }
        for (tool, _, _) in crate::probes::checks::plan::PR_16_08_CALLS {
            assert!(
                schema_tool_names().contains(&format!("{SCHEMA_TOOL_PREFIX}{tool}")),
                "{tool}"
            );
        }
    }
}
