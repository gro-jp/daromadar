//! The verifier's report (spec 08 §8.3): findings, anchors and tails, the text form, the `--json` form, and the exit
//! code of `daromadar audit verify` (spec 09 §9.2).
//!
//! A finding's `detail` holds codes and numbers only, never payload text (spec 14 INV-02). The list of findings is
//! capped at [`MAX_FINDINGS`] per chain; the cap limits what is listed, never the counts or the exit code (spec 08
//! §8.2): [`VerifyReport::error_count`] counts every Error, listed or not.

use std::fmt::Write as _;

use daromadar_types::WorkspaceId;
use serde::Serialize;
use uuid::Uuid;

use crate::{HexDigest, HexKeyId};

/// The most findings one chain's report lists (spec 08 §8.2).
pub const MAX_FINDINGS: usize = 1_000;

/// How bad a finding is (spec 08 §8.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Tamper evidence: `audit verify` exits 9.
    Error,
    /// Reported; the exit code stays 0.
    Warning,
}

code_enum! {
    /// The finding codes of spec 08 §8.3, written as the spec writes them.
    pub enum FindingCode {
        GenesisMismatch => "GENESIS_MISMATCH",
        SeqGap => "SEQ_GAP",
        SeqDuplicate => "SEQ_DUPLICATE",
        PrevHashMismatch => "PREV_HASH_MISMATCH",
        EntryHashMismatch => "ENTRY_HASH_MISMATCH",
        PayloadHashMismatch => "PAYLOAD_HASH_MISMATCH",
        PayloadMissing => "PAYLOAD_MISSING",
        PurgeWithoutRecord => "PURGE_WITHOUT_RECORD",
        PurgedPayloadMismatch => "PURGED_PAYLOAD_MISMATCH",
        TimeRegression => "TIME_REGRESSION",
        HeadMismatch => "HEAD_MISMATCH",
        CheckpointBadSignature => "CHECKPOINT_BAD_SIGNATURE",
        CheckpointKeyUnknown => "CHECKPOINT_KEY_UNKNOWN",
        CheckpointHashMismatch => "CHECKPOINT_HASH_MISMATCH",
        CheckpointBeyondHead => "CHECKPOINT_BEYOND_HEAD",
        CheckpointChainBroken => "CHECKPOINT_CHAIN_BROKEN",
        CheckpointFileMissing => "CHECKPOINT_FILE_MISSING",
        CheckpointDbMismatch => "CHECKPOINT_DB_MISMATCH",
        CheckpointExternalAhead => "CHECKPOINT_EXTERNAL_AHEAD",
        CheckpointExternalMismatch => "CHECKPOINT_EXTERNAL_MISMATCH",
        KeyExternalMismatch => "KEY_EXTERNAL_MISMATCH",
        KeyChangeUnendorsed => "KEY_CHANGE_UNENDORSED",
        UnknownEventType => "UNKNOWN_EVENT_TYPE",
        UnsignedCheckpoint => "UNSIGNED_CHECKPOINT",
        NoCheckpoint => "NO_CHECKPOINT",
        ExternalUnavailable => "EXTERNAL_UNAVAILABLE",
        SupersededByRestore => "SUPERSEDED_BY_RESTORE",
    }
}

impl FindingCode {
    /// The last five codes of spec 08 §8.3 are Warnings; every other code is an Error.
    pub const fn severity(self) -> Severity {
        match self {
            FindingCode::UnknownEventType
            | FindingCode::UnsignedCheckpoint
            | FindingCode::NoCheckpoint
            | FindingCode::ExternalUnavailable
            | FindingCode::SupersededByRestore => Severity::Warning,
            _ => Severity::Error,
        }
    }

    /// The warnings that stand for many checkpoints at once (count and range in `detail`), so the text form shows
    /// their detail in the summary line.
    const fn is_aggregate(self) -> bool {
        matches!(
            self,
            FindingCode::UnsignedCheckpoint | FindingCode::SupersededByRestore
        )
    }
}

/// One finding (spec 08 §8.3). `detail` holds codes and numbers only, never payload text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub code: FindingCode,
    pub seq: Option<u64>,
    pub checkpoint_no: Option<u64>,
    pub detail: String,
}

impl Finding {
    /// A finding with the severity of its code.
    pub fn new(
        code: FindingCode,
        seq: Option<u64>,
        checkpoint_no: Option<u64>,
        detail: impl Into<String>,
    ) -> Finding {
        Finding {
            severity: code.severity(),
            code,
            seq,
            checkpoint_no,
            detail: detail.into(),
        }
    }
}

/// The findings of one chain while the verifier runs: every finding is counted, the first [`MAX_FINDINGS`] are
/// listed.
#[derive(Debug, Default)]
pub(crate) struct Findings {
    pub(crate) list: Vec<Finding>,
    pub(crate) errors: u64,
    pub(crate) warnings: u64,
}

impl Findings {
    pub(crate) fn push(&mut self, f: Finding) {
        match f.severity {
            Severity::Error => self.errors += 1,
            Severity::Warning => self.warnings += 1,
        }
        if self.list.len() < MAX_FINDINGS {
            self.list.push(f);
        }
    }

    pub(crate) fn add(
        &mut self,
        code: FindingCode,
        seq: Option<u64>,
        checkpoint_no: Option<u64>,
        detail: impl Into<String>,
    ) {
        self.push(Finding::new(code, seq, checkpoint_no, detail));
    }
}

/// Where an anchoring checkpoint was found (spec 08 §8.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointSource {
    File,
    Db,
    Mirror,
    Clickhouse,
}

impl CheckpointSource {
    const fn as_str(self) -> &'static str {
        match self {
            CheckpointSource::File => "file",
            CheckpointSource::Db => "db",
            CheckpointSource::Mirror => "mirror",
            CheckpointSource::Clickhouse => "clickhouse",
        }
    }
}

/// A checkpoint that anchors the chain (spec 08 §8.3): the newest signed one (`anchor`) or the newest unsigned one
/// newer than it (`unsigned_anchor`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AnchorInfo {
    pub checkpoint_no: u64,
    pub seq: u64,
    pub signed_at_ms: Option<i64>,
    pub key_id: Option<HexKeyId>,
    pub source: CheckpointSource,
}

/// Which keys the verifier trusted (spec 08 §8.1). Until `m4-telemetry` the key set is always empty
/// ([`KeyTrust::None`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyTrust {
    /// `--trust-key` keys.
    TrustKeyArgs,
    /// A `--keys` file the owner keeps off the machine.
    ExternalFile,
    /// The local `keys.jsonl`.
    LocalFile,
    /// No key: the key set is empty.
    None,
}

impl KeyTrust {
    /// The report's `key trust` line (spec 08 §8.1).
    pub const fn text(self) -> &'static str {
        match self {
            KeyTrust::TrustKeyArgs => "--trust-key keys given on the command line",
            KeyTrust::ExternalFile => "--keys file kept outside the data directory",
            KeyTrust::LocalFile => {
                "local keys.jsonl (trust on first use; a data-dir writer can replace it)"
            }
            KeyTrust::None => "none (no signing key yet)",
        }
    }
}

/// An external checkpoint copy (spec 08 §8.2 step 7).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalSource {
    Clickhouse,
    Mirror,
}

/// What the verifier did with an external copy (spec 08 §8.1, §8.2 step 7).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ExternalStatus {
    /// Compared: `rows` checkpoints, of which `behind` are missing from the copy (it lags).
    Compared { rows: u64, behind: u64 },
    /// Configured but not reachable (`EXTERNAL_UNAVAILABLE`).
    Unavailable,
    /// Not configured, or not read before `m4-telemetry`; no finding.
    Disabled,
}

/// One external source's line of the report.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExternalSourceReport {
    pub source: ExternalSource,
    #[serde(flatten)]
    pub status: ExternalStatus,
}

/// The verification result of one chain (spec 08 §8.3). `head_seq` and `head_hash` are the last entry the verifier
/// read; a chain row that disagrees with them is `HEAD_MISMATCH`.
///
/// Beyond spec 08 §8.3's fields, `error_count` and `warning_count` count every finding, also those past the
/// [`MAX_FINDINGS`] cap, so the exit code never depends on the cap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    pub chain_id: Uuid,
    pub workspace_id: WorkspaceId,
    pub entries_checked: u64,
    pub head_seq: u64,
    pub head_hash: HexDigest,
    pub purged_payloads: u64,
    /// The newest signed, valid checkpoint.
    pub anchor: Option<AnchorInfo>,
    /// The entries after `anchor` (all of them without one): not covered by a signed checkpoint.
    pub unanchored_tail: Option<(u64, u64)>,
    /// The newest unsigned checkpoint at or below the head that passed every checkpoint check and is newer than
    /// `anchor`. It holds against a database-only writer only (spec 14 ADV-04a).
    pub unsigned_anchor: Option<AnchorInfo>,
    /// The entries after the newer of `anchor` and `unsigned_anchor` (all of them without either): protected by the
    /// database alone.
    pub db_only_tail: Option<(u64, u64)>,
    /// Unsigned checkpoints newer than `anchor`, which no signature covers yet.
    pub pending_checkpoints: u32,
    pub key_trust: KeyTrust,
    pub external: Vec<ExternalSourceReport>,
    pub findings: Vec<Finding>,
    pub error_count: u64,
    pub warning_count: u64,
}

/// The exit status of `daromadar audit verify` (spec 08 §8.3, spec 09 §9.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum VerifyExit {
    /// 0: no Error finding.
    Ok,
    /// 9 (VERIFY_FAILED): at least one Error finding, i.e. tamper evidence.
    VerifyFailed,
    /// 12 (UNAVAILABLE): verification could not run.
    Unavailable,
    /// 2 (USAGE): bad arguments.
    Usage,
}

impl VerifyExit {
    /// The process exit code of spec 09 §9.2.
    pub const fn code(self) -> u8 {
        match self {
            VerifyExit::Ok => 0,
            VerifyExit::VerifyFailed => 9,
            VerifyExit::Unavailable => 12,
            VerifyExit::Usage => 2,
        }
    }

    /// The exit status of a run that produced `reports`: 9 when any report has an Error, listed or not.
    pub fn of(reports: &[VerifyReport]) -> VerifyExit {
        if reports.iter().any(|r| r.error_count > 0) {
            VerifyExit::VerifyFailed
        } else {
            VerifyExit::Ok
        }
    }
}

impl VerifyReport {
    /// The exit status of this chain alone.
    pub fn exit(&self) -> VerifyExit {
        VerifyExit::of(std::slice::from_ref(self))
    }

    /// The findings with `code`, among those listed.
    pub fn findings_with(&self, code: FindingCode) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(move |f| f.code == code)
    }

    /// The text block of this chain (spec 08 §8.3).
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "workspace {}  chain {}",
            self.workspace_id, self.chain_id
        );
        let mut line = |label: &str, value: &str| {
            let _ = writeln!(out, "  {label:<12} {value}");
        };
        line("entries", &self.entries_text());
        line(
            "head",
            &format!("seq {}  {}", self.head_seq, short_hash(&self.head_hash)),
        );
        line(
            "anchor",
            &self
                .anchor
                .map_or_else(|| "none signed".to_owned(), |a| anchor_text(&a)),
        );
        if let Some(u) = &self.unsigned_anchor {
            line(
                "db anchor",
                &format!(
                    "checkpoint #{}  seq {}  unsigned: holds against a database-only writer only",
                    u.checkpoint_no, u.seq
                ),
            );
        }
        line("tail", &self.tail_text());
        line("key trust", self.key_trust.text());
        line("external", &self.external_text());
        line("findings", &self.findings_text());
        for f in self
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
        {
            line("", &finding_text(f));
        }
        line("result", &self.result_text());
        out
    }

    fn entries_text(&self) -> String {
        if self.entries_checked == 0 {
            return "none".to_owned();
        }
        let mut text = format!("1..{} checked", self.head_seq);
        if self.entries_checked != self.head_seq {
            let _ = write!(text, " ({} entries read)", self.entries_checked);
        }
        if self.purged_payloads > 0 {
            let _ = write!(text, " ({} payloads purged)", self.purged_payloads);
        }
        text
    }

    fn tail_text(&self) -> String {
        let range =
            |(a, b): (u64, u64)| format!("seq {a}..{b} ({} entries)", b.saturating_sub(a) + 1);
        match (self.anchor, self.unsigned_anchor) {
            (Some(_), None) => self.unanchored_tail.map_or_else(
                || "none: the head is covered by a signed checkpoint".to_owned(),
                |t| format!("{} not covered by a signed checkpoint", range(t)),
            ),
            (_, Some(_)) => {
                let db = self.db_only_tail.map_or_else(
                    || "no entries after the newest checkpoint".to_owned(),
                    |t| format!("{} after the newest checkpoint", range(t)),
                );
                match self.unanchored_tail {
                    Some((a, b)) => {
                        format!("{db}; seq {a}..{b} not covered by a signed checkpoint")
                    }
                    None => db,
                }
            }
            (None, None) => self.unanchored_tail.map_or_else(
                || "none".to_owned(),
                |t| format!("{} not covered by any checkpoint", range(t)),
            ),
        }
    }

    fn external_text(&self) -> String {
        let parts: Vec<String> = self
            .external
            .iter()
            .map(|e| {
                let name = match e.source {
                    ExternalSource::Clickhouse => "clickhouse",
                    ExternalSource::Mirror => "mirror",
                };
                match e.status {
                    ExternalStatus::Compared { rows, behind } => {
                        format!("{name}: {rows} checkpoints compared, {behind} behind")
                    }
                    ExternalStatus::Unavailable => format!("{name}: unavailable"),
                    ExternalStatus::Disabled => format!("{name}: disabled"),
                }
            })
            .collect();
        parts.join("; ")
    }

    fn findings_text(&self) -> String {
        if self.error_count == 0 && self.warning_count == 0 {
            return "none".to_owned();
        }
        let count = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        let mut counts = Vec::new();
        if self.error_count > 0 {
            counts.push(count(self.error_count, "error"));
        }
        if self.warning_count > 0 {
            counts.push(count(self.warning_count, "warning"));
        }
        let mut codes: Vec<String> = Vec::new();
        for f in &self.findings {
            let item = if f.code.is_aggregate() {
                format!("{}: {}", f.code, f.detail)
            } else {
                f.code.to_string()
            };
            if !codes.contains(&item) {
                codes.push(item);
            }
        }
        let listed = u64::try_from(self.findings.len()).unwrap_or(u64::MAX);
        let unlisted = (self.error_count + self.warning_count).saturating_sub(listed);
        let mut text = format!("{} ({})", counts.join(", "), codes.join(", "));
        if unlisted > 0 {
            let _ = write!(text, "; {unlisted} more not listed");
        }
        text
    }

    fn result_text(&self) -> String {
        if self.error_count > 0 {
            let n = self.error_count;
            return format!(
                "FAILED: tamper evidence found ({n} error{})",
                if n == 1 { "" } else { "s" }
            );
        }
        match (self.anchor, self.unsigned_anchor) {
            (Some(a), None) => format!("OK: tamper-evident through seq {}", a.seq),
            (Some(a), Some(u)) => format!(
                "OK: tamper-evident through seq {}; a database-only writer is detected through seq {}",
                a.seq, u.seq
            ),
            (None, Some(u)) => format!(
                "OK: no tamper found; a database-only writer is detected through seq {}; a writer of the \
                 database and <data>/checkpoints is not detected (no signed checkpoint)",
                u.seq
            ),
            (None, None) => {
                "OK: no tamper found; no checkpoint yet, so a consistent rewrite of the chain is \
                             not detected"
                    .to_owned()
            }
        }
    }
}

/// The text of several chains: one block each, separated by a blank line.
pub fn reports_text(reports: &[VerifyReport]) -> String {
    reports
        .iter()
        .map(VerifyReport::to_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `--json` form (spec 08 §8.3): an array of reports with hex digests.
pub fn reports_json(reports: &[VerifyReport]) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(reports)
}

/// `9f2c41…e1`: the first six and the last two hex digits (spec 08 §8.3's text form).
fn short_hash(h: &HexDigest) -> String {
    let hex = h.to_string();
    format!("{}…{}", &hex[..6], &hex[hex.len() - 2..])
}

fn anchor_text(a: &AnchorInfo) -> String {
    let mut text = format!("checkpoint #{}  seq {}", a.checkpoint_no, a.seq);
    if let Some(t) = a.signed_at_ms {
        let _ = write!(text, "  signed {}", utc_text(t));
    }
    if let Some(k) = a.key_id {
        let _ = write!(text, "  key {k}");
    }
    let _ = write!(text, " ({})", a.source.as_str());
    text
}

fn finding_text(f: &Finding) -> String {
    let mut text = f.code.to_string();
    if let Some(no) = f.checkpoint_no {
        let _ = write!(text, " checkpoint #{no}");
    }
    if let Some(seq) = f.seq {
        let _ = write!(text, " seq {seq}");
    }
    if !f.detail.is_empty() {
        let _ = write!(text, ": {}", f.detail);
    }
    text
}

/// `ms` since the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ` (UTC), with the civil-from-days algorithm of the proleptic
/// Gregorian calendar.
fn utc_text(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests;
