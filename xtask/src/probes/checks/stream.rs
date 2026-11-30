//! Claude `--output-format stream-json` as the checks read it.
//!
//! The reader is deliberately lenient (spec 05 §4.5): every stdout line that parses as a JSON object
//! becomes a [`Message`] that keeps the whole value (unknown fields included), classified by its
//! `type` (and `subtype` for `system`) into a [`Kind`]. Blank lines are skipped; any other line
//! (not JSON, or JSON that is not an object) is counted in [`Stream::non_json_lines`]; a `type` the
//! reader does not know is kept as [`Kind::Other`] and counted in [`Stream::other_types`]. Nothing
//! here decides what a probe expects: the accessors only extract what the evaluators compare.
//!
//! Message shapes used (spec 05 §5.4–§5.6, research: claude Q2a–Q2c): `system/init`, other
//! `system/<subtype>` (`status`, `api_retry`, `compact_boundary`, …), `assistant` (`message.id`,
//! `message.content[]` with `text` and `tool_use` blocks, `message.usage`), `user` (`isReplay`,
//! `message.content[]` with `tool_result` blocks), `result`, `rate_limit_event`, and the control
//! envelopes `control_request`, `control_response`, `control_cancel_request`, plus `stream_event`.

use std::collections::BTreeMap;

use serde_json::Value;

/// The prefix of every daromadar MCP tool name as Claude shows it (spec 05 §5.5).
pub const DAROMADAR_TOOL_PREFIX: &str = "mcp__daromadar__";

/// The one non-MCP tool name the init gate allows (spec 05 §5.5, research: claude Q1a).
pub const END_CONVERSATION: &str = "EndConversation";

/// The discriminator of one stdout message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// `system` / `init`.
    Init,
    /// `system` with another subtype (empty when the subtype is missing).
    System(String),
    /// `assistant`.
    Assistant,
    /// `user` (replayed input and tool results).
    User,
    /// `result`.
    Result,
    /// `rate_limit_event`.
    RateLimitEvent,
    /// `control_request`.
    ControlRequest,
    /// `control_response`.
    ControlResponse,
    /// `control_cancel_request`.
    ControlCancelRequest,
    /// `stream_event`.
    StreamEvent,
    /// Any other `type` value.
    Other(String),
    /// An object without a string `type`.
    Untyped,
}

impl Kind {
    /// The kind of one parsed message.
    pub fn of(value: &Value) -> Self {
        let Some(ty) = value.get("type").and_then(Value::as_str) else {
            return Self::Untyped;
        };
        match ty {
            "system" => match value.get("subtype").and_then(Value::as_str) {
                Some("init") => Self::Init,
                Some(subtype) => Self::System(subtype.to_owned()),
                None => Self::System(String::new()),
            },
            "assistant" => Self::Assistant,
            "user" => Self::User,
            "result" => Self::Result,
            "rate_limit_event" => Self::RateLimitEvent,
            "control_request" => Self::ControlRequest,
            "control_response" => Self::ControlResponse,
            "control_cancel_request" => Self::ControlCancelRequest,
            "stream_event" => Self::StreamEvent,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// One stdout message.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// 1-based line number in `stdout.jsonl`.
    pub line: usize,
    /// Its discriminator.
    pub kind: Kind,
    /// The whole parsed object, unknown fields included.
    pub value: Value,
}

/// A `tool_use` block of an assistant message.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolUse {
    /// Line of the assistant message.
    pub line: usize,
    /// `message.id` of the assistant message.
    pub message_id: Option<String>,
    /// The block's `id` (what the matching `tool_result` names).
    pub id: String,
    /// The tool name as the model called it (`mcp__daromadar__probe_echo`).
    pub name: String,
    /// The arguments.
    pub input: Value,
}

/// A `tool_result` block of a user message.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResultBlock {
    /// Line of the user message.
    pub line: usize,
    /// The `tool_use_id` it answers.
    pub tool_use_id: String,
    /// `is_error` (false when absent).
    pub is_error: bool,
    /// The text the model was handed: a string `content`, or the `text` blocks of an array joined
    /// with `\n` (an image block becomes `[image]`).
    pub text: String,
}

/// A parsed stdout capture.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    /// Every JSON object line, in order.
    pub messages: Vec<Message>,
    /// 1-based numbers of the lines that are neither blank nor a JSON object.
    pub non_json_lines: Vec<usize>,
    /// Counts of [`Kind::Other`] types and of [`Kind::Untyped`] (key `""`).
    pub other_types: BTreeMap<String, usize>,
}

impl Stream {
    /// Parses stdout lines (as captured, without their `\n`).
    pub fn parse(lines: &[String]) -> Self {
        let mut out = Self::default();
        for (index, raw) in lines.iter().enumerate() {
            let line = index + 1;
            let text = raw.trim();
            if text.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(text) {
                Ok(value) if value.is_object() => {
                    let kind = Kind::of(&value);
                    match &kind {
                        Kind::Other(ty) => *out.other_types.entry(ty.clone()).or_default() += 1,
                        Kind::Untyped => *out.other_types.entry(String::new()).or_default() += 1,
                        _ => {}
                    }
                    out.messages.push(Message { line, kind, value });
                }
                _ => out.non_json_lines.push(line),
            }
        }
        out
    }

    /// Messages of one kind, in order.
    pub fn of_kind(&self, kind: &Kind) -> Vec<&Message> {
        self.messages.iter().filter(|m| &m.kind == kind).collect()
    }

    /// The first `system/init`.
    pub fn init(&self) -> Option<&Message> {
        self.messages.iter().find(|m| m.kind == Kind::Init)
    }

    /// Every `system/<subtype>` message with this subtype (not `init`).
    pub fn system(&self, subtype: &str) -> Vec<&Message> {
        self.messages
            .iter()
            .filter(|m| matches!(&m.kind, Kind::System(s) if s == subtype))
            .collect()
    }

    /// Every `result`, in order.
    pub fn results(&self) -> Vec<&Message> {
        self.of_kind(&Kind::Result)
    }

    /// The first `result` (the terminal event the harness waits for, spec 05 §5.4).
    pub fn first_result(&self) -> Option<&Message> {
        self.messages.iter().find(|m| m.kind == Kind::Result)
    }

    /// Whether a replayed user message (`isReplay: true`) acknowledged the input.
    pub fn replay_acknowledged(&self) -> bool {
        self.messages.iter().any(|m| {
            m.kind == Kind::User && m.value.get("isReplay").and_then(Value::as_bool) == Some(true)
        })
    }

    /// Every `tool_use` block of every assistant message.
    pub fn tool_uses(&self) -> Vec<ToolUse> {
        let mut out = Vec::new();
        for m in self.messages.iter().filter(|m| m.kind == Kind::Assistant) {
            let message_id = m
                .value
                .pointer("/message/id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            for block in content_blocks(&m.value) {
                if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                    continue;
                }
                out.push(ToolUse {
                    line: m.line,
                    message_id: message_id.clone(),
                    id: str_of(block, "id").to_owned(),
                    name: str_of(block, "name").to_owned(),
                    input: block.get("input").cloned().unwrap_or(Value::Null),
                });
            }
        }
        out
    }

    /// The `tool_use` blocks calling the daromadar tool `tool` (bare name, `probe_echo`).
    pub fn daromadar_tool_uses(&self, tool: &str) -> Vec<ToolUse> {
        let full = format!("{DAROMADAR_TOOL_PREFIX}{tool}");
        self.tool_uses()
            .into_iter()
            .filter(|u| u.name == full)
            .collect()
    }

    /// Every `tool_result` block of every user message.
    pub fn tool_results(&self) -> Vec<ToolResultBlock> {
        let mut out = Vec::new();
        for m in self.messages.iter().filter(|m| m.kind == Kind::User) {
            for block in content_blocks(&m.value) {
                if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                out.push(ToolResultBlock {
                    line: m.line,
                    tool_use_id: str_of(block, "tool_use_id").to_owned(),
                    is_error: block.get("is_error").and_then(Value::as_bool) == Some(true),
                    text: block.get("content").map(content_text).unwrap_or_default(),
                });
            }
        }
        out
    }

    /// The `tool_result` answering the `tool_use` with this id.
    pub fn tool_result_for(&self, tool_use_id: &str) -> Option<ToolResultBlock> {
        self.tool_results()
            .into_iter()
            .find(|r| r.tool_use_id == tool_use_id)
    }

    /// The text blocks of every assistant message, with their lines.
    pub fn assistant_texts(&self) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        for m in self.messages.iter().filter(|m| m.kind == Kind::Assistant) {
            for block in content_blocks(&m.value) {
                if block.get("type").and_then(Value::as_str) == Some("text") {
                    out.push((m.line, str_of(block, "text").to_owned()));
                }
            }
        }
        out
    }

    /// `message.usage.output_tokens` of every assistant line, grouped by `message.id` in order of
    /// first appearance (one API message can span several stdout lines; spec 05 §5.6 dedupes by
    /// id). A line without an id is its own group `line:<n>`; a line without the field adds nothing.
    pub fn output_tokens_by_message(&self) -> Vec<(String, Vec<u64>)> {
        let mut out: Vec<(String, Vec<u64>)> = Vec::new();
        for m in self.messages.iter().filter(|m| m.kind == Kind::Assistant) {
            let id = m
                .value
                .pointer("/message/id")
                .and_then(Value::as_str)
                .map_or_else(|| format!("line:{}", m.line), str::to_owned);
            let tokens = m
                .value
                .pointer("/message/usage/output_tokens")
                .and_then(Value::as_u64);
            let index = match out.iter().position(|(i, _)| *i == id) {
                Some(index) => index,
                None => {
                    out.push((id, Vec::new()));
                    out.len() - 1
                }
            };
            if let Some(tokens) = tokens {
                out[index].1.push(tokens);
            }
        }
        out
    }
}

/// The input-side token counts of one process's own API requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputCounts {
    /// `input_tokens`.
    pub input: u64,
    /// `cache_read_input_tokens`.
    pub cache_read: u64,
    /// `cache_creation_input_tokens`.
    pub cache_creation: u64,
}

impl Stream {
    /// Σ over distinct `message.id` of assistant `message.usage` input and cache counts (spec 05 §9.2
    /// rule 3: each message is one API request; the last line of a message counts). `None` when no
    /// assistant message carries `usage.input_tokens`. Output tokens are left out on purpose: the
    /// per-message `output_tokens` is a `message_start` placeholder (rule 1).
    pub fn input_counts(&self) -> Option<InputCounts> {
        let mut by_message: BTreeMap<String, InputCounts> = BTreeMap::new();
        for m in self.messages.iter().filter(|m| m.kind == Kind::Assistant) {
            let Some(usage) = m.value.pointer("/message/usage") else {
                continue;
            };
            let get = |key: &str| usage.get(key).and_then(Value::as_u64);
            let Some(input) = get("input_tokens") else {
                continue;
            };
            let id = m
                .value
                .pointer("/message/id")
                .and_then(Value::as_str)
                .map_or_else(|| format!("line:{}", m.line), str::to_owned);
            by_message.insert(
                id,
                InputCounts {
                    input,
                    cache_read: get("cache_read_input_tokens").unwrap_or(0),
                    cache_creation: get("cache_creation_input_tokens").unwrap_or(0),
                },
            );
        }
        if by_message.is_empty() {
            return None;
        }
        Some(
            by_message
                .values()
                .fold(InputCounts::default(), |a, b| InputCounts {
                    input: a.input + b.input,
                    cache_read: a.cache_read + b.cache_read,
                    cache_creation: a.cache_creation + b.cache_creation,
                }),
        )
    }

    /// Why a turn failed for a reason that has nothing to do with the probed fact: an authentication,
    /// quota, overload or other API error (spec 05 §5.6: `result.api_error_status`, assistant `error`,
    /// a `rejected` `rate_limit_event`), an error result whose text names one ([`outside_words`]), or a
    /// retry that never recovered. `None` for a turn with a success result, or without any such signal.
    pub fn outside_failure(&self) -> Option<String> {
        if self
            .first_result()
            .is_some_and(|r| result_success(&r.value))
        {
            return None;
        }
        for m in self.messages.iter().rev() {
            let class = match &m.kind {
                Kind::Result => match m.value.get("api_error_status").and_then(Value::as_i64) {
                    Some(401 | 403) => Some("authentication error".to_owned()),
                    Some(429) => Some("quota or rate limit".to_owned()),
                    Some(status @ 500..=599) => Some(format!("API overload or outage ({status})")),
                    Some(status) => Some(format!("API error {status}")),
                    None => error_text_names_one(&m.value)
                        .then(|| "an error result that names an outside reason".to_owned()),
                },
                Kind::Assistant => match str_of(&m.value, "error") {
                    "" => None,
                    "rate_limit" => Some("quota or rate limit".to_owned()),
                    other => Some(format!("API error {other}")),
                },
                Kind::RateLimitEvent => {
                    let status = m
                        .value
                        .pointer("/rate_limit_info/status")
                        .or_else(|| m.value.get("status"))
                        .and_then(Value::as_str);
                    (status == Some("rejected")).then(|| "quota or rate limit".to_owned())
                }
                Kind::System(sub) if sub == "api_retry" => {
                    Some(format!("API retry ({})", str_of(&m.value, "error")))
                }
                _ => None,
            };
            if class.is_some() {
                return class;
            }
        }
        None
    }
}

/// `message.content` as a list of blocks (a string content is no block).
fn content_blocks(value: &Value) -> &[Value] {
    value
        .pointer("/message/content")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// A string field, or `""`.
pub fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The text of a `content` value: a string as is; for an array, string items and `text` blocks
/// joined with `\n`, image blocks as `[image]`; anything else as compact JSON.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => s.clone(),
                Value::Object(_) => match item.get("type").and_then(Value::as_str) {
                    Some("text") => str_of(item, "text").to_owned(),
                    Some("image") => "[image]".to_owned(),
                    _ => super::evidence::compact(item),
                },
                other => super::evidence::compact(other),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => super::evidence::compact(other),
    }
}

/// Whether a `result` message is a success: `subtype == "success"`, `is_error` not true, and no
/// `api_error_status` (a result that carries one is not evidence of anything but the API error).
pub fn result_success(result: &Value) -> bool {
    str_of(result, "subtype") == "success"
        && result.get("is_error").and_then(Value::as_bool) != Some(true)
        && result.get("api_error_status").is_none_or(Value::is_null)
}

/// Whether a text of the CLI (an error result, stderr, a line that is not JSON) names a reason outside
/// any probed fact: a login, a plan limit, the network or the API itself. Such a text is never evidence
/// of what it says; it only keeps a check from taking the failure for an answer.
pub fn outside_words(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "not logged in",
        "logged out",
        "log in",
        "login",
        "oauth",
        "authenticat",
        "unauthorized",
        "api key",
        "credential",
        "keychain",
        "errsec",
        "expired",
        "usage limit",
        "session limit",
        "weekly limit",
        "rate limit",
        "rate_limit",
        "quota",
        "billing",
        "credit balance",
        "overloaded",
        "api error",
        "internal server error",
        "service unavailable",
        "econnrefused",
        "econnreset",
        "etimedout",
        "enotfound",
        "eai_again",
        "enetunreach",
        "fetch failed",
    ];
    let lower = text.to_ascii_lowercase();
    WORDS.iter().any(|word| lower.contains(word))
}

/// Whether the text of an error result names an outside reason.
fn error_text_names_one(result: &Value) -> bool {
    outside_words(str_of(result, "result"))
        || result
            .get("errors")
            .is_some_and(|errors| outside_words(&super::evidence::compact(errors)))
}

/// `subtype` of a result (or `?`), with `is_error` when it is true.
pub fn result_class(result: &Value) -> String {
    let subtype = match str_of(result, "subtype") {
        "" => "?",
        s => s,
    };
    if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        format!("{subtype} (is_error)")
    } else {
        subtype.to_owned()
    }
}

/// The names of `init.mcp_servers[]` with their status (`daromadar=connected`).
pub fn mcp_server_states(init: &Value) -> Vec<(String, String)> {
    init.get("mcp_servers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|s| (str_of(s, "name").to_owned(), str_of(s, "status").to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `init.mcp_servers` shows `daromadar` with status `connected`.
pub fn daromadar_connected(init: &Value) -> bool {
    mcp_server_states(init)
        .iter()
        .any(|(name, status)| name == "daromadar" && status == "connected")
}

/// The string entries of `init.tools` (non-strings skipped).
pub fn init_tools(init: &Value) -> Vec<String> {
    init.get("tools")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_classifies_and_keeps_unknowns() {
        let stream = Stream::parse(&lines(&[
            r#"{"type":"system","subtype":"init","tools":[],"future":1}"#,
            "",
            "not json",
            "[1,2]",
            r#"{"type":"system","subtype":"api_retry","error":"rate_limit"}"#,
            r#"{"type":"control_response","response":{"subtype":"success"}}"#,
            r#"{"type":"brand_new","x":1}"#,
            r#"{"no_type":true}"#,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]));
        assert_eq!(stream.messages.len(), 6);
        assert_eq!(stream.non_json_lines, vec![3, 4]);
        assert_eq!(stream.other_types.get("brand_new"), Some(&1));
        assert_eq!(stream.other_types.get(""), Some(&1));
        let init = stream.init().unwrap();
        assert_eq!(init.line, 1);
        assert_eq!(init.value["future"], 1);
        assert_eq!(stream.system("api_retry").len(), 1);
        assert_eq!(stream.of_kind(&Kind::ControlResponse).len(), 1);
        assert!(result_success(&stream.first_result().unwrap().value));
    }

    #[test]
    fn tool_blocks_and_usage_groups() {
        let stream = Stream::parse(&lines(&[
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t1","name":"mcp__daromadar__probe_echo","input":{"text":"a"}}],"usage":{"output_tokens":1}}}"#,
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"hi"}],"usage":{"output_tokens":7}}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"x"},{"type":"image"}],"is_error":true}]}}"#,
            r#"{"type":"user","isReplay":true,"message":{"content":"prompt"}}"#,
        ]));
        let uses = stream.daromadar_tool_uses("probe_echo");
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].input, json!({"text": "a"}));
        let result = stream.tool_result_for("t1").unwrap();
        assert!(result.is_error);
        assert_eq!(result.text, "x\n[image]");
        assert_eq!(
            stream.output_tokens_by_message(),
            vec![("m1".to_owned(), vec![1, 7])]
        );
        assert_eq!(stream.assistant_texts(), vec![(2, "hi".to_owned())]);
        assert!(stream.replay_acknowledged());
    }

    #[test]
    fn input_counts_take_the_last_line_of_each_message_and_no_output() {
        let stream = Stream::parse(&lines(&[
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":4,"cache_read_input_tokens":10,"output_tokens":1}}}"#,
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":4,"cache_read_input_tokens":10,"cache_creation_input_tokens":2,"output_tokens":9}}}"#,
            r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":3}}}"#,
            r#"{"type":"assistant","message":{"id":"m3"}}"#,
        ]));
        assert_eq!(
            stream.input_counts(),
            Some(InputCounts {
                input: 7,
                cache_read: 10,
                cache_creation: 2
            })
        );
        assert_eq!(Stream::parse(&[]).input_counts(), None);
    }

    #[test]
    fn outside_failures_are_classified_and_a_success_has_none() {
        for (line, want) in [
            (
                r#"{"type":"result","subtype":"success","is_error":true,"api_error_status":401}"#,
                "authentication",
            ),
            (
                r#"{"type":"result","subtype":"error_during_execution","api_error_status":403}"#,
                "authentication",
            ),
            (
                r#"{"type":"result","subtype":"error_during_execution","api_error_status":429}"#,
                "quota",
            ),
            (
                r#"{"type":"result","subtype":"error_during_execution","api_error_status":529}"#,
                "overload",
            ),
            (
                r#"{"type":"assistant","error":"rate_limit","message":{}}"#,
                "quota",
            ),
            (
                r#"{"type":"assistant","error":"overloaded","message":{}}"#,
                "overloaded",
            ),
            (
                r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}"#,
                "quota",
            ),
            (
                r#"{"type":"system","subtype":"api_retry","error":"connection"}"#,
                "retry (connection)",
            ),
            (
                r#"{"type":"result","subtype":"success","is_error":false,"api_error_status":529}"#,
                "overload",
            ),
            (
                r#"{"type":"result","subtype":"success","is_error":true,"result":"Please run /login"}"#,
                "names an outside reason",
            ),
            (
                r#"{"type":"result","subtype":"error_during_execution","errors":["Connection error. (ECONNRESET)"]}"#,
                "names an outside reason",
            ),
        ] {
            let class = Stream::parse(&lines(&[line])).outside_failure();
            assert!(
                class.as_ref().is_some_and(|c| c.contains(want)),
                "{line}: {class:?}"
            );
        }
        for line in [
            r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#,
            r#"{"type":"result","subtype":"error_during_execution","errors":["Session 0 not found"]}"#,
            r#"{"type":"result","subtype":"success","api_error_status":null,"result":"about a login"}"#,
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#,
        ] {
            assert_eq!(Stream::parse(&lines(&[line])).outside_failure(), None);
        }
        let recovered = Stream::parse(&lines(&[
            r#"{"type":"system","subtype":"api_retry","error":"overloaded"}"#,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]));
        assert_eq!(recovered.outside_failure(), None);
    }

    #[test]
    fn init_helpers() {
        let init = json!({"tools": ["a", 1, "b"], "mcp_servers": [{"name": "daromadar", "status": "failed"}]});
        assert_eq!(init_tools(&init), vec!["a", "b"]);
        assert!(!daromadar_connected(&init));
        assert_eq!(
            result_class(&json!({"subtype": "error_during_execution", "is_error": true})),
            "error_during_execution (is_error)"
        );
        assert_eq!(content_text(&json!("plain")), "plain");
    }
}
