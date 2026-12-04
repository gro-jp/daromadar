//! The tool catalog (spec 16 §5): one [`ToolSpec`] per tool, in listing order, and the plain-data descriptors
//! derived from it.
//!
//! The catalog is fixed for the life of the process (spec 16 §5.1). [`ToolCatalog::build`] drops the groups that
//! `[tools]` or `[dev]` disable and never changes the order. Run-level restrictions (skills, taint, presets) are
//! policy decisions and never change the list.
//!
//! By milestone (spec 16 §5.2): the M2 catalog is rows 28 to 31, `ask_user`, `notify_user`, `artifact_read` and,
//! with cargo feature `dev-tools` and `[dev] tools = true`, `dev_effect_append`. Each later milestone adds the
//! rows of the handlers it builds, with a changelog line in spec 16 §5.3 and regenerated goldens
//! (`testdata/tools_list.json` and the `catalog_digest` golden).
//!
//! The dev row, its group, binding variant and parser are compiled under `cfg(any(test, feature = "dev-tools"))`:
//! the crate's own unit tests always cover the M2 acceptance tool, which the fast tier (run without
//! `--all-features`) would otherwise never reach, while a library build without the feature has no dev row. The
//! doctest on [`ToolCatalog::build`] checks that second half, because doctests link the library as a dependent
//! crate does.
//!
//! Titles: spec 16 names the field but fixes no text; the titles below are the M2 choice, recorded for the spec
//! write-back of spec 11 §3.4.

use crate::config::ToolsConfig;
use daromadar_types::ToolClass;
use daromadar_types::canon::{self, Encoder, Value};
use daromadar_types::dispatch::{ToolAnnotations, ToolDescriptor, ToolLatency};

use crate::binding::HttpMethod;

/// One catalog entry (spec 16 §5.1).
#[derive(Debug)]
pub struct ToolSpec {
    /// `^[a-z][a-z0-9_]{0,40}$`, so it fits `mcp__daromadar__<name>` and Codex's name sanitising.
    pub name: &'static str,
    /// Human-readable title (`tools/list` `title`).
    pub title: &'static str,
    /// Model-facing description (spec 16 §5.4).
    pub description: &'static str,
    /// JSON Schema text of the arguments, `schemas/<name>.json` (spec 16 §5.4).
    pub input_schema: &'static str,
    /// The tool's [`ToolClass`], fixed or by HTTP method.
    pub class: ClassRule,
    /// The Cedar action (spec 07 §4.2), fixed or by HTTP method.
    pub action: ActionRule,
    /// The four MCP hints, always explicit.
    pub annotations: Annotations,
    /// JSON (`Fast`) or SSE (`Slow`) response.
    pub latency: Latency,
    /// The `[tools]` group that can disable the tool.
    pub group: ToolGroup,
    /// Top-level string fields that may move to an artifact (spec 16 §6.4).
    pub spill_fields: &'static [&'static str],
}

/// How a tool's [`ToolClass`] is decided.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ClassRule {
    /// Always this class.
    Fixed(ToolClass),
    /// `GET`/`HEAD` → `Read`, any other method → `Effect` (`http_request`).
    ByHttpMethod,
}

impl ClassRule {
    /// The class for a call; `None` when the rule needs a method and none is given.
    pub fn resolve(self, method: Option<HttpMethod>) -> Option<ToolClass> {
        match self {
            ClassRule::Fixed(class) => Some(class),
            ClassRule::ByHttpMethod => method.map(|m| {
                if m.is_read() {
                    ToolClass::Read
                } else {
                    ToolClass::Effect
                }
            }),
        }
    }
}

/// How a tool's Cedar action is decided.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ActionRule {
    /// Always this action.
    Fixed(&'static str),
    /// `GET`/`HEAD` → `http_get`, any other method → `http_mutate` (`http_request`).
    ByHttpMethod,
}

impl ActionRule {
    /// The action for a call; `None` when the rule needs a method and none is given.
    pub fn resolve(self, method: Option<HttpMethod>) -> Option<&'static str> {
        match self {
            ActionRule::Fixed(action) => Some(action),
            ActionRule::ByHttpMethod => method.map(|m| {
                if m.is_read() {
                    "http_get"
                } else {
                    "http_mutate"
                }
            }),
        }
    }
}

/// The four MCP annotation hints of a tool (spec 16 §5.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Annotations {
    /// `readOnlyHint`.
    pub read_only: bool,
    /// `destructiveHint`.
    pub destructive: bool,
    /// `idempotentHint`.
    pub idempotent: bool,
    /// `openWorldHint`.
    pub open_world: bool,
}

/// Whether a tool answers with one JSON body or a stream (spec 16 §3.5).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Latency {
    /// One JSON body.
    Fast,
    /// An SSE stream with keep-alives and progress.
    Slow,
}

/// The `[tools]` group a tool belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ToolGroup {
    /// `memory_*`.
    Memory,
    /// `vault_list_handles`.
    Vault,
    /// `http_request`.
    Http,
    /// `browser_*`; dropped by `[tools] browser = false`.
    Browser,
    /// `workspace_*`; dropped by `[tools] workspace = false`.
    Workspace,
    /// `schedule_*`.
    Schedule,
    /// `ask_user`, `notify_user`.
    Interact,
    /// `artifact_read`.
    Artifact,
    /// `dev_effect_append`; listed only with `[dev] tools = true`.
    #[cfg(any(test, feature = "dev-tools"))]
    Dev,
}

impl ToolGroup {
    /// `true` when `cfg` keeps the group in the catalog.
    pub fn enabled(self, cfg: &ToolsConfig) -> bool {
        match self {
            ToolGroup::Browser => cfg.browser,
            ToolGroup::Workspace => cfg.workspace,
            #[cfg(any(test, feature = "dev-tools"))]
            ToolGroup::Dev => cfg.dev_tools,
            ToolGroup::Memory
            | ToolGroup::Vault
            | ToolGroup::Http
            | ToolGroup::Schedule
            | ToolGroup::Interact
            | ToolGroup::Artifact => true,
        }
    }
}

/// Spec 16 §5.4.28.
pub(crate) static ASK_USER: ToolSpec = ToolSpec {
    name: "ask_user",
    title: "Ask the owner",
    description: "Ask the owner a question and wait for the answer. After calling this, call no more tools and end \
                  your turn. The answer starts your next turn. Use it when you need a decision, missing information \
                  or confirmation.",
    input_schema: include_str!("../schemas/ask_user.json"),
    class: ClassRule::Fixed(ToolClass::Read),
    action: ActionRule::Fixed("interact"),
    annotations: Annotations {
        read_only: false,
        destructive: false,
        idempotent: false,
        open_world: false,
    },
    latency: Latency::Fast,
    group: ToolGroup::Interact,
    spill_fields: &[],
};

/// Spec 16 §5.4.29.
pub(crate) static NOTIFY_USER: ToolSpec = ToolSpec {
    name: "notify_user",
    title: "Notify the owner",
    description: "Send the owner a short notification (console and CLI). It does not wait for a reply. Use ask_user \
                  when you need an answer.",
    input_schema: include_str!("../schemas/notify_user.json"),
    class: ClassRule::Fixed(ToolClass::IdempotentWrite),
    action: ActionRule::Fixed("interact"),
    annotations: Annotations {
        read_only: false,
        destructive: false,
        idempotent: true,
        open_world: false,
    },
    latency: Latency::Fast,
    group: ToolGroup::Interact,
    spill_fields: &[],
};

/// Spec 16 §5.4.30.
pub(crate) static ARTIFACT_READ: ToolSpec = ToolSpec {
    name: "artifact_read",
    title: "Read an artifact",
    description: "Read part of a stored artifact, such as the rest of a long result that was cut. Read in windows \
                  with offset and limit (characters), or search for a string to find offsets.",
    input_schema: include_str!("../schemas/artifact_read.json"),
    class: ClassRule::Fixed(ToolClass::Read),
    action: ActionRule::Fixed("artifact_read"),
    annotations: Annotations {
        read_only: true,
        destructive: false,
        idempotent: true,
        open_world: false,
    },
    latency: Latency::Fast,
    group: ToolGroup::Artifact,
    spill_fields: &[],
};

/// Spec 16 §5.4.31 (feature `dev-tools` only).
#[cfg(any(test, feature = "dev-tools"))]
pub(crate) static DEV_EFFECT_APPEND: ToolSpec = ToolSpec {
    name: "dev_effect_append",
    title: "Append to the dev effects log",
    description: "Development only. Append one line to daromadar's dev effects log.",
    input_schema: include_str!("../schemas/dev_effect_append.json"),
    class: ClassRule::Fixed(ToolClass::Effect),
    action: ActionRule::Fixed("dev_effect"),
    annotations: Annotations {
        read_only: false,
        destructive: true,
        idempotent: false,
        open_world: false,
    },
    latency: Latency::Fast,
    group: ToolGroup::Dev,
    spill_fields: &[],
};

/// Every catalog row this build knows, in spec 16 §5.2 order (rows 28 to 31 at M2).
pub(crate) static ROWS: &[&ToolSpec] = &[
    &ASK_USER,
    &NOTIFY_USER,
    &ARTIFACT_READ,
    #[cfg(any(test, feature = "dev-tools"))]
    &DEV_EFFECT_APPEND,
];

/// The catalog of one process: the catalog rows whose group the configuration keeps, in table order.
#[derive(Clone, Debug)]
pub struct ToolCatalog {
    specs: Vec<&'static ToolSpec>,
}

impl ToolCatalog {
    /// Drops the groups disabled in `[tools]` and `[dev]`; never changes the order.
    ///
    /// `dev_effect_append` is listed only in a build with feature `dev-tools` and with `[dev] tools = true`
    /// (spec 16 §5.2 row 31):
    ///
    /// ```
    /// use daromadar_tools::{ToolCatalog, ToolsConfig};
    /// let dev = ToolsConfig { dev_tools: true, ..ToolsConfig::default() };
    /// let listed = ToolCatalog::build(&dev).get("dev_effect_append").is_some();
    /// assert_eq!(listed, cfg!(feature = "dev-tools"));
    /// assert!(ToolCatalog::build(&ToolsConfig::default()).get("dev_effect_append").is_none());
    /// ```
    pub fn build(cfg: &ToolsConfig) -> ToolCatalog {
        ToolCatalog {
            specs: ROWS
                .iter()
                .copied()
                .filter(|s| s.group.enabled(cfg))
                .collect(),
        }
    }

    /// The spec of a listed tool.
    pub fn get(&self, name: &str) -> Option<&'static ToolSpec> {
        self.specs.iter().copied().find(|s| s.name == name)
    }

    /// The listed specs in catalog order.
    pub fn iter(&self) -> impl Iterator<Item = &'static ToolSpec> + '_ {
        self.specs.iter().copied()
    }

    /// The number of listed tools.
    pub fn len(&self) -> usize {
        self.specs.len()
    }

    /// `true` when nothing is listed.
    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    /// The descriptors in catalog order (spec 16 §5.1).
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.iter().map(descriptor).collect()
    }
}

/// The plain-data descriptor of one spec, with the input schema parsed.
///
/// A schema text that does not parse (a build defect that the catalog tests rule out) becomes a schema that
/// admits no argument object, so the tool fails closed instead of accepting anything.
pub fn descriptor(spec: &ToolSpec) -> ToolDescriptor {
    let input_schema = serde_json::from_str(spec.input_schema).unwrap_or_else(|_| {
        serde_json::json!({"type": "object", "additionalProperties": false, "properties": {}, "maxProperties": 0})
    });
    ToolDescriptor {
        name: spec.name.to_owned(),
        title: spec.title.to_owned(),
        description: spec.description.to_owned(),
        input_schema,
        annotations: ToolAnnotations {
            read_only: spec.annotations.read_only,
            destructive: spec.annotations.destructive,
            idempotent: spec.annotations.idempotent,
            open_world: spec.annotations.open_world,
        },
        latency: match spec.latency {
            Latency::Fast => ToolLatency::Fast,
            Latency::Slow => ToolLatency::Slow,
        },
    }
}

/// The descriptor names in catalog order: spec 05's `expected_tools` (spec 16 §5.1).
pub fn expected_tools(descriptors: &[ToolDescriptor]) -> Vec<String> {
    descriptors.iter().map(|d| d.name.clone()).collect()
}

/// Canon domain of the catalog digest.
pub const CATALOG_DOMAIN: &str = "daromadar.tool.catalog.v1";
/// Canon domain of one descriptor inside the catalog digest.
pub const DESCRIPTOR_DOMAIN: &str = "daromadar.tool.descriptor.v1";

/// SHA-256 of the canon record `daromadar.tool.catalog.v1` (spec 16 §5.1): tag 1 `List<Record>` of one
/// `daromadar.tool.descriptor.v1` record per descriptor in order, each with 1 `Str` name, 2 `Str` title,
/// 3 `Str` description, 4 `Json` input schema, 5 to 8 `Bool` readOnly, destructive, idempotent and openWorld
/// hints.
pub fn catalog_digest(descriptors: &[ToolDescriptor]) -> [u8; 32] {
    match encode_catalog(descriptors) {
        Ok(bytes) => canon::sha256(&bytes),
        // Only `TooLarge` is reachable (a catalog over 16 MiB); a digest over the error domain keeps the value
        // distinct from every encodable catalog.
        Err(_) => canon::sha256(b"daromadar.tool.catalog.v1/unencodable"),
    }
}

fn encode_catalog(descriptors: &[ToolDescriptor]) -> Result<Vec<u8>, canon::CanonError> {
    let mut records = Vec::with_capacity(descriptors.len());
    for d in descriptors {
        let mut e = Encoder::new(DESCRIPTOR_DOMAIN)?;
        e.field(1, Value::Str(&d.name))?
            .field(2, Value::Str(&d.title))?
            .field(3, Value::Str(&d.description))?
            .field(4, Value::Json(&d.input_schema))?
            .field(5, Value::Bool(d.annotations.read_only))?
            .field(6, Value::Bool(d.annotations.destructive))?
            .field(7, Value::Bool(d.annotations.idempotent))?
            .field(8, Value::Bool(d.annotations.open_world))?;
        records.push(Value::Record(e.finish_record()));
    }
    let mut e = Encoder::new(CATALOG_DOMAIN)?;
    e.field(1, Value::List(records))?;
    Ok(e.finish())
}

/// The `tools/list` `tools` array of spec 16 §5.3 for `descriptors`: `name`, `title`, `description`,
/// `inputSchema` and the four `annotations`, no `outputSchema`, `icons` or `_meta`. `serde_json` keeps object keys
/// sorted, so the serialised bytes are fixed (`testdata/tools_list.json`).
pub fn tools_list_json(descriptors: &[ToolDescriptor]) -> serde_json::Value {
    serde_json::Value::Array(
        descriptors
            .iter()
            .map(|d| {
                serde_json::json!({
                    "name": d.name,
                    "title": d.title,
                    "description": d.description,
                    "inputSchema": d.input_schema,
                    "annotations": {
                        "readOnlyHint": d.annotations.read_only,
                        "destructiveHint": d.annotations.destructive,
                        "idempotentHint": d.annotations.idempotent,
                        "openWorldHint": d.annotations.open_world,
                    },
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests;
