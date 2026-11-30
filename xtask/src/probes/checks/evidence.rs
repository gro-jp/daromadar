//! Scrub-safe evidence text and the verdict builder every evaluator uses.
//!
//! Evidence is copied into `verdict.toml` and, through the owner, into the one-line registry
//! `result`, so it must stay short and must never carry a secret or a personal detail (module docs
//! of [`super`]). Every observed string goes through [`observed`]: [`scrub`] replaces tokens,
//! bearer values, credential shapes, e-mail addresses, paths under a home or temp directory and
//! UUIDs with placeholders (the subset of spec 11 §9's scrub rules that can appear in a CLI's
//! output), turns control characters into spaces, and [`clip`] cuts the text to a bounded length.
//!
//! Sources name where a fact was seen, relative to the probe's raw directory
//! (`<variant>/<file>[:<line>]`, line numbers 1-based). A fact read from another probe's capture
//! is prefixed with that probe's id (`PC-1:main/server.jsonl:9`), because the evaluator does not
//! know the other run's timestamp directory.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::plan::{self, Method};
use super::stream::{Kind, str_of};
use super::{CheckInputs, Evidence, Status, Verdict};
use crate::probes::run::capture::{Capture, ProbeRun, files};

/// Longest `observed` text kept in one evidence entry (characters).
pub const MAX_OBSERVED_CHARS: usize = 600;

/// Longest verdict summary (characters): one registry `result` line.
pub const MAX_SUMMARY_CHARS: usize = 240;

/// Replacement rules, applied in order.
static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        // spec 16 §4.1 tokens (the probe server's own and any other `dmcp_` value)
        (r"dmcp_[A-Za-z0-9_-]{4,}", "dmcp_***"),
        // any other bearer value
        (r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}", "Bearer REDACTED"),
        // credential shapes of spec 11 §9
        (r"\bsk-[A-Za-z0-9_-]{6,}", "REDACTED-TOKEN"),
        (
            r"\beyJ[A-Za-z0-9_-]{6,}(?:\.[A-Za-z0-9_-]+)*",
            "REDACTED-TOKEN",
        ),
        (r"\bya29\.[A-Za-z0-9._-]{6,}", "REDACTED-TOKEN"),
        (r"\bAIza[A-Za-z0-9_-]{6,}", "REDACTED-TOKEN"),
        (r"\b1//0[A-Za-z0-9_-]{6,}", "REDACTED-TOKEN"),
        (r"\bgh[pousr]_[A-Za-z0-9]{6,}", "REDACTED-TOKEN"),
        (r"\bgithub_pat_[A-Za-z0-9_]{6,}", "REDACTED-TOKEN"),
        // e-mail addresses
        (
            r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}",
            "user@example.invalid",
        ),
        // paths under a home or the macOS per-user temp directory
        (r"/(?:Users|home)/[^/\s\x22'\\]+", "/HOME"),
        (r"/(?:private/)?var/folders/[^\s\x22'\\]*", "/TMP"),
        // UUIDs (session, request and message ids)
        (
            r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
            "<uuid>",
        ),
    ]
    .into_iter()
    .filter_map(|(pattern, with)| Regex::new(pattern).ok().map(|re| (re, with)))
    .collect()
});

/// Replaces secrets and personal details with placeholders and control characters with spaces.
pub fn scrub(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    for (re, with) in RULES.iter() {
        out = re.replace_all(&out, *with).into_owned();
    }
    out
}

/// The first `max` characters of `text`, with `…` appended when it was cut.
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Scrubbed and clipped observed text.
pub fn observed(text: &str) -> String {
    clip(&scrub(text), MAX_OBSERVED_CHARS)
}

/// Compact JSON text of a value (empty for a value that cannot be written, which serde_json never
/// produces for a parsed `Value`).
pub fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// Whether a string looks like an enum value, safe to record verbatim: 1–40 characters of
/// `[A-Za-z0-9_.:-]`, not a UUID and not a long hex or base64-like run (an id or a token).
pub fn enum_like(text: &str) -> bool {
    let len = text.chars().count();
    (1..=40).contains(&len)
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
        && !(len >= 16 && text.chars().filter(char::is_ascii_digit).count() * 3 >= len)
        && !scrub(text).contains("<uuid>")
}

/// Whether a JSON key names an identifier or credential whose value is never recorded (`id`,
/// `uuid`, `session_id`, `*_id`, `*Id`, `*email*`, `account*`, `org*`, `*token` (a token, not a
/// token count such as `output_tokens`), `*secret*`, `*password*`, `cookie`).
pub fn id_like_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "id"
        || lower == "uuid"
        || lower == "cookie"
        || lower.ends_with("_id")
        || key.ends_with("Id")
        || lower.contains("email")
        || lower.starts_with("account")
        || lower.starts_with("org")
        || lower.ends_with("token")
        || lower.contains("secret")
        || lower.contains("password")
}

/// Exit description of a capture: `code 0`, `signal 15`, or `not reaped`.
pub fn exit_text(capture: &Capture) -> String {
    match capture.exit {
        Some(exit) => match (exit.code, exit.signal) {
            (Some(code), _) => format!("code {code}"),
            (None, Some(signal)) => format!("signal {signal}"),
            (None, None) => "ended without code or signal".to_owned(),
        },
        None => "not reaped".to_owned(),
    }
}

/// The first non-empty stderr line of a capture, scrubbed (the error class an evaluator records).
pub fn stderr_head(capture: &Capture) -> Option<String> {
    capture
        .stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| clip(&scrub(l), 200))
}

/// Whether the captures of a probe are those of a run of the CLI, so that its version matters: the self-test,
/// the process formats and the binary observation ask nothing about the certified version.
fn about_the_cli(probe: &str) -> bool {
    let about = |v: &plan::Variant| {
        !matches!(
            v.method,
            Method::ServerSelfTest | Method::ProcessFormats | Method::BinaryObservation
        )
    };
    plan::plan(probe).is_none_or(|p| p.variants.iter().any(about))
}

/// Whether a capture is Claude's: those of the Codex and agy groups have versions of their own.
fn is_claude(capture: &Capture) -> bool {
    !["PX-", "P-CX-", "PA-", "P-AG-"]
        .iter()
        .any(|group| capture.probe.starts_with(group))
}

/// The version that a Claude capture has instead of `certified`: the first word of `--version`, or what its
/// `system/init` says. `None` when both are the certified one (an init without the field says nothing).
pub fn other_version(capture: &Capture, certified: &str) -> Option<String> {
    const FIELD: &str = "claude_code_version";
    if !is_claude(capture) {
        return None;
    }
    let said = capture.cli_version.split_whitespace().next().unwrap_or("");
    if said != certified {
        return Some(if said.is_empty() { "unknown" } else { said }.to_owned());
    }
    let init = capture
        .stdout
        .iter()
        .filter(|line| line.contains(FIELD))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|value| Kind::of(value) == Kind::Init)?;
    let said = str_of(&init, FIELD);
    (!said.is_empty() && said != certified).then(|| said.to_owned())
}

/// Collects evidence for one probe and turns it into a [`Verdict`].
#[derive(Debug, Clone)]
pub struct Report {
    probe: String,
    certified: String,
    evidence: Vec<Evidence>,
    /// What is missing from a record that the verdict rests on.
    gap: Option<String>,
    /// The version of a capture the verdict rests on, when it is not the certified one.
    version: Option<String>,
}

impl Report {
    /// An empty report for the probe of `run`, which rests on its captures.
    pub fn of(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Self {
        let mut report = Self {
            probe: run.probe.clone(),
            certified: inputs.certified_version.to_owned(),
            evidence: Vec::new(),
            gap: None,
            version: None,
        };
        for capture in &run.captures {
            report.rests_on(capture);
        }
        report
    }

    /// Notes that the verdict also rests on `capture` (of another probe's run).
    pub fn rests_on(&mut self, capture: &Capture) {
        let name = format!("{}/{}", capture.probe, capture.variant);
        if let (None, Some(what)) = (&self.gap, capture.incomplete.first()) {
            self.gap = Some(format!("{name}: {what}"));
        }
        if self.version.is_none() && about_the_cli(&self.probe) {
            self.version =
                other_version(capture, &self.certified).map(|version| format!("{name}: {version}"));
        }
    }

    /// The probe id.
    pub fn probe(&self) -> &str {
        &self.probe
    }

    /// Adds one fact; `label` and `observed` are scrubbed and clipped.
    pub fn add(&mut self, label: &str, observed_text: impl AsRef<str>, source: impl Into<String>) {
        self.evidence.push(Evidence {
            label: clip(&scrub(label), 160),
            observed: observed(observed_text.as_ref()),
            source: source.into(),
        });
    }

    /// The source string for `file` (and an optional 1-based line) of `capture`.
    pub fn src(&self, capture: &Capture, file: &str, line: Option<usize>) -> String {
        let mut out = String::new();
        if capture.probe != self.probe {
            out.push_str(&capture.probe);
            out.push(':');
        }
        out.push_str(&capture.variant);
        out.push('/');
        out.push_str(file);
        if let Some(line) = line {
            out.push(':');
            out.push_str(&line.to_string());
        }
        out
    }

    /// The source of a stdout line.
    pub fn stdout_src(&self, capture: &Capture, line: usize) -> String {
        self.src(capture, files::STDOUT, Some(line))
    }

    /// The source of a server-log line.
    pub fn server_src(&self, capture: &Capture, line: usize) -> String {
        self.src(capture, files::SERVER, Some(line))
    }

    /// The source of `exit.toml`.
    pub fn exit_src(&self, capture: &Capture) -> String {
        self.src(capture, files::EXIT, None)
    }

    /// Records the exit of a capture.
    pub fn add_exit(&mut self, capture: &Capture) {
        let source = self.exit_src(capture);
        let mut text = exit_text(capture);
        if capture.timed_out {
            text.push_str(" (runner timed out waiting)");
        }
        self.add(&format!("{} exit", capture.variant), text, source);
    }

    /// Records the first stderr line of a capture, if any.
    pub fn add_stderr_head(&mut self, capture: &Capture) {
        if let Some(head) = stderr_head(capture) {
            let source = self.src(capture, files::STDERR, None);
            self.add(&format!("{} stderr", capture.variant), head, source);
        }
    }

    /// The verdict: status, a scrubbed one-line summary and the evidence. A record with a gap
    /// ([`Capture::incomplete`]: the runner stopped the CLI, or a part could not be read or written) decides
    /// nothing, and neither does a run of another CLI version than the certified one: `pass` and `fail` become
    /// `needs-human`. The summary of every verdict says so, because it can be the answer.
    pub fn finish(self, status: Status, summary: impl AsRef<str>) -> Verdict {
        let reason = match (&self.gap, &self.version) {
            (Some(gap), _) => format!("the record has a gap ({})", clip(gap, 80)),
            (None, Some(version)) => format!(
                "another CLI version than the certified {} ({})",
                self.certified,
                clip(version, 60)
            ),
            (None, None) => return self.verdict(status, summary.as_ref()),
        };
        let word = match status {
            Status::Pass => ", so this is no pass",
            Status::Fail => ", so this is no fail",
            Status::NeedsHuman => "",
        };
        let summary = format!("{reason}{word}: {}", summary.as_ref());
        self.verdict(Status::NeedsHuman, &summary)
    }

    /// A `fail` that what is there proves, whatever is missing: an init line, a hook witness or a request
    /// in the server log exists only if the probed fact is so.
    pub fn refuted(self, summary: impl AsRef<str>) -> Verdict {
        self.verdict(Status::Fail, summary.as_ref())
    }

    fn verdict(self, status: Status, summary: &str) -> Verdict {
        Verdict {
            probe: self.probe,
            status,
            summary: clip(&scrub(summary), MAX_SUMMARY_CHARS),
            evidence: self.evidence,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_replaces_secrets_and_personal_details() {
        let text = "Bearer dmcp_AbCdEfGhIjKlMnOp sk-ant-abcdef123 user.name@corp.example \
                    /Users/someone/x /home/someone/y /var/folders/ab/T/z \
                    00000000-0000-7000-8000-000000000001 ghp_abcdefghij eyJhbGciOiJIUzI1NiJ9.e30.x";
        let out = scrub(text);
        for leaked in [
            "AbCdEf",
            "sk-ant",
            "corp.example",
            "someone",
            "ab/T",
            "000000000001",
            "ghp_",
            "eyJhbG",
        ] {
            assert!(!out.contains(leaked), "{leaked} in {out}");
        }
        assert!(out.contains("dmcp_***"));
        assert!(out.contains("/HOME/x"));
        assert!(out.contains("user@example.invalid"));
        assert_eq!(scrub(&out), out, "idempotent");
        assert_eq!(scrub("a\nb\tc"), "a b c");
    }

    #[test]
    fn clip_and_enum_like() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert!(enum_like("five_hour"));
        assert!(enum_like("allowed_warning"));
        assert!(!enum_like(""));
        assert!(!enum_like("has space"));
        assert!(!enum_like("00000000-0000-7000-8000-000000000001"));
        assert!(!enum_like("1234567890123456"));
        assert!(id_like_key("session_id"));
        assert!(id_like_key("uuid"));
        assert!(id_like_key("accountUuid"));
        assert!(id_like_key("organizationId"));
        assert!(id_like_key("toolUseId"));
        assert!(!id_like_key("status"));
        assert!(!id_like_key("resetsAt"));
        assert!(!id_like_key("valid"));
    }
}
