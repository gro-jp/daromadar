//! The record lines of the probe methods that start no model turn and print no stream-json:
//! [`Method::BinaryObservation`](super::plan::Method::BinaryObservation) (P-CL-12),
//! [`Method::ProcessFormats`](super::plan::Method::ProcessFormats) (P-SYS-01) and
//! [`Method::ServerSelfTest`](super::plan::Method::ServerSelfTest) (PR-16-06).
//!
//! The runner writes them, one JSON object per line with a `record` key, into the variant's
//! `Capture::stdout`; their shapes are defined by the runner in `run::capture`'s module docs and
//! mirrored here as serde types (unknown fields ignored, missing optional fields defaulted, an
//! unknown `record` kind skipped). The records are recordings, never judgements: the evaluators
//! compare them with the specs.
//!
//! ```text
//! {"record":"binary","when":"start"|"end","path","size","mtime_ms","sha256","version"}
//! {"record":"wrapper","pid"}
//! {"record":"command","argv":[…],"exit":{"code","signal"},"stdout","stderr","env"?:{…}}
//! {"record":"file","path","content"}
//! {"record":"link","path","target"}
//! {"record":"exchange","step","request":{"headers","body"},"status","headers","stream","body","head_ms","elapsed_ms"}
//! {"record":"exchange","step","request":{…},"error"}
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::probes::run::capture::Capture;
use crate::probes::run::spawn::ExitInfo;

/// When a binary observation was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// At the start of the invocation.
    Start,
    /// At the end of the invocation.
    End,
}

/// The CLI binary's identity at one moment (spec 05 §4.3). Its `path` is read but never put into
/// evidence (it may lie under the owner's home).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryObservation {
    /// Start or end of the invocation (`when` on the wire).
    #[serde(rename = "when")]
    pub phase: Phase,
    /// The resolved path.
    #[serde(default)]
    pub path: Option<String>,
    /// Size in bytes.
    pub size: u64,
    /// Modification time, epoch milliseconds.
    pub mtime_ms: i64,
    /// Lowercase hex SHA-256.
    pub sha256: String,
    /// `--version` output, trimmed.
    pub version: String,
}

/// One OS command and its raw output (P-SYS-01: `sysctl` and `ps` on macOS, `ps` on Linux).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRecord {
    /// Program and arguments (the wrapper's pid appears literally).
    pub argv: Vec<String>,
    /// What the command got besides the wrapper's environment (`TZ`, `LC_ALL` of Linux `ps`); empty when nothing.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// How it ended; `None` when it was not reaped.
    #[serde(default)]
    pub exit: Option<ExitInfo>,
    /// Raw stdout.
    #[serde(default)]
    pub stdout: String,
    /// Raw stderr.
    #[serde(default)]
    pub stderr: String,
}

/// One scripted HTTP exchange of the server self-test (PR-16-06).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Exchange {
    /// The step name (`legacy-initialize-2025-06-18`, `modern-discover`, …).
    pub step: String,
    /// What was sent: `{"headers": {…}, "body": …}`.
    #[serde(default)]
    pub request: Value,
    /// HTTP status (absent when the exchange failed).
    #[serde(default)]
    pub status: Option<u16>,
    /// Response headers, names lowercased.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// The response was `text/event-stream`.
    #[serde(default)]
    pub stream: bool,
    /// The JSON body, or the array of SSE `data:` payloads, or text, or `null`.
    #[serde(default)]
    pub body: Value,
    /// Time to the first byte of the response.
    #[serde(default)]
    pub head_ms: Option<u64>,
    /// Time to the end of the response.
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    /// Why the exchange failed, when it did.
    #[serde(default)]
    pub error: Option<String>,
}

impl Exchange {
    /// The JSON-RPC reply to this exchange's request id: the body when it is an object, or the
    /// SSE payload carrying the id with a `result` or `error`.
    pub fn reply(&self) -> Option<&Value> {
        let id = self.request.pointer("/body/id");
        match &self.body {
            Value::Object(_) => Some(&self.body),
            Value::Array(items) => items.iter().find(|v| {
                v.get("id") == id && (v.get("result").is_some() || v.get("error").is_some())
            }),
            _ => None,
        }
    }

    /// The response `content-type`, or `""`.
    pub fn content_type(&self) -> &str {
        self.headers.get("content-type").map_or("", String::as_str)
    }
}

/// One record line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum Record {
    /// P-CL-12.
    Binary(BinaryObservation),
    /// P-SYS-01: the wrapper's pid.
    Wrapper {
        /// The wrapper's pid.
        pid: u32,
    },
    /// P-SYS-01 (macOS).
    Command(CommandRecord),
    /// P-SYS-01 (Linux): a `/proc` file.
    File {
        /// The path read.
        path: String,
        /// Its content, or `error: …`.
        #[serde(default)]
        content: String,
    },
    /// P-SYS-01 (Linux): a `/proc` link.
    Link {
        /// The link read.
        path: String,
        /// Its target, or `error: …`.
        #[serde(default)]
        target: String,
    },
    /// PR-16-06.
    Exchange(Exchange),
}

/// The records of a capture with their 1-based stdout line numbers (other lines skipped).
pub fn records(capture: &Capture) -> Vec<(usize, Record)> {
    capture
        .stdout
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            serde_json::from_str::<Record>(line.trim())
                .ok()
                .map(|r| (i + 1, r))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_parse_the_runner_shapes() {
        let lines = [
            r#"{"record":"binary","when":"start","path":"/DATA/bin/claude","size":1,"mtime_ms":2,"sha256":"ab","version":"2.1.332 (Claude Code)"}"#,
            r#"{"record":"wrapper","pid":42}"#,
            r#"{"record":"command","argv":["/bin/ps","-o","comm=","-p","42"],"exit":{"code":0,"signal":null},"stdout":"/bin/sh","stderr":""}"#,
            r#"{"record":"file","path":"/proc/42/stat","content":"42 (sh) S"}"#,
            r#"{"record":"link","path":"/proc/42/exe","target":"/usr/bin/dash"}"#,
            r#"{"record":"exchange","step":"s","request":{"headers":{},"body":{"id":3}},"status":200,"headers":{"content-type":"text/event-stream"},"stream":true,"body":[{"method":"x"},{"id":3,"result":{}}],"elapsed_ms":5,"future":1}"#,
            r#"{"record":"exchange","step":"t","request":{"headers":{},"body":{}},"error":"refused"}"#,
            r#"{"record":"unknown_kind"}"#,
            "not json",
        ];
        let mut c = crate::probes::checks::testkit::capture("P", "main", "", "");
        c.stdout = lines.iter().map(|s| (*s).to_owned()).collect();
        let parsed = records(&c);
        assert_eq!(parsed.len(), 7);
        assert!(matches!(
            &parsed[0].1,
            Record::Binary(BinaryObservation {
                phase: Phase::Start,
                size: 1,
                ..
            })
        ));
        assert!(matches!(parsed[1].1, Record::Wrapper { pid: 42 }));
        let Record::Command(cmd) = &parsed[2].1 else {
            panic!()
        };
        assert_eq!(cmd.exit.and_then(|e| e.code), Some(0));
        let Record::Exchange(x) = &parsed[5].1 else {
            panic!()
        };
        assert_eq!(x.reply().unwrap()["id"], 3);
        assert_eq!(x.content_type(), "text/event-stream");
        let Record::Exchange(failed) = &parsed[6].1 else {
            panic!()
        };
        assert_eq!(failed.error.as_deref(), Some("refused"));
        assert_eq!(parsed[6].0, 7);
    }
}
