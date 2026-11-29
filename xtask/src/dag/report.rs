//! Violations and how `cargo xtask dag` prints them (spec 00 §3.2 "Output").
//!
//! Text mode prints one line per finding:
//!
//! ```text
//! DAG-R2 zaamin-core [x86_64-apple-darwin] normal: forbidden crate `reqwest` via zaamin-core -> foo 1.2.0 -> reqwest 0.13.5
//! DAG-R1 nuqta-hnsw: undeclared workspace edge nuqta-hnsw -> silsila-core (dev)
//! warning (unified-only) DAG-R2 nuqta-core [aarch64-apple-darwin] dev: ...
//! ```
//!
//! `--json` prints one array of objects with the keys `rule`, `crate`, `target`, `kind`, `path` (the keys spec
//! 00 §3.2 names) plus `severity` and `message`.

use serde::Serialize;

/// Whether a finding fails the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// A rule violation: `cargo xtask dag` exits 1.
    Error,
    /// A hit in the workspace-unified graph that the per-package resolution did not confirm (spec 00 §3.2
    /// step 2): printed as `warning (unified-only)`, exit status unaffected.
    Warning,
}

/// One finding of one rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Violation {
    /// Whether the finding fails the run.
    pub severity: Severity,
    /// Rule id: `R1` … `R12`, or `MAP` for the crate-map check (member list and spec 00 §2 rows differ).
    pub rule: &'static str,
    /// The crate the finding is about.
    #[serde(rename = "crate")]
    pub krate: String,
    /// The target triple, for findings on a resolved graph.
    pub target: Option<String>,
    /// The closure or edge kind (`normal`, `dev`, `build`), when the finding is about one.
    pub kind: Option<&'static str>,
    /// The offending path: crate names for declared edges, `name version` entries for resolved paths, or the
    /// file(s) for text findings.
    pub path: Vec<String>,
    /// Human-readable explanation.
    pub message: String,
}

impl Violation {
    /// A new error finding with no target, kind or path.
    #[must_use]
    pub fn error(rule: &'static str, krate: &str, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            rule,
            krate: krate.to_owned(),
            target: None,
            kind: None,
            path: Vec::new(),
            message: message.into(),
        }
    }

    /// Sets the target triple.
    #[must_use]
    pub fn on_target(mut self, target: &str) -> Self {
        self.target = Some(target.to_owned());
        self
    }

    /// Sets the edge or closure kind.
    #[must_use]
    pub fn with_kind(mut self, kind: &'static str) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Sets the path.
    #[must_use]
    pub fn with_path(mut self, path: Vec<String>) -> Self {
        self.path = path;
        self
    }

    /// Turns the finding into a `warning (unified-only)`.
    #[must_use]
    pub fn unified_only(mut self) -> Self {
        self.severity = Severity::Warning;
        self
    }

    /// The one-line text form.
    #[must_use]
    pub fn line(&self) -> String {
        let mut line = String::new();
        if self.severity == Severity::Warning {
            line.push_str("warning (unified-only) ");
        }
        line.push_str("DAG-");
        line.push_str(self.rule);
        line.push(' ');
        line.push_str(&self.krate);
        // Resolved-graph findings print `[target] kind`; declared-edge findings carry the kind in the message
        // (`… (dev)`), as the two example lines of spec 00 §3.2 show. `--json` always has both fields.
        if let Some(target) = &self.target {
            line.push_str(" [");
            line.push_str(target);
            line.push(']');
            if let Some(kind) = self.kind {
                line.push(' ');
                line.push_str(kind);
            }
        }
        line.push_str(": ");
        line.push_str(&self.message);
        line
    }
}

/// Every finding of one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    findings: Vec<Violation>,
}

impl Report {
    /// Adds a finding.
    pub fn push(&mut self, finding: Violation) {
        self.findings.push(finding);
    }

    /// Adds every finding of `other`.
    pub fn extend(&mut self, other: impl IntoIterator<Item = Violation>) {
        self.findings.extend(other);
    }

    /// The findings, sorted (errors first, then by rule number, crate, target, message) and without
    /// duplicates.
    #[must_use]
    pub fn sorted(&self) -> Vec<Violation> {
        let mut all = self.findings.clone();
        all.sort_by(|a, b| {
            (
                a.severity,
                rule_order(a.rule),
                &a.krate,
                &a.target,
                &a.kind,
                &a.message,
                &a.path,
            )
                .cmp(&(
                    b.severity,
                    rule_order(b.rule),
                    &b.krate,
                    &b.target,
                    &b.kind,
                    &b.message,
                    &b.path,
                ))
        });
        all.dedup();
        all
    }

    /// Number of errors (findings that fail the run).
    #[must_use]
    pub fn error_count(&self) -> usize {
        self.sorted()
            .iter()
            .filter(|v| v.severity == Severity::Error)
            .count()
    }

    /// Number of `warning (unified-only)` findings.
    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.sorted()
            .iter()
            .filter(|v| v.severity == Severity::Warning)
            .count()
    }

    /// The text form: one line per finding.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.sorted().iter().map(Violation::line).collect()
    }

    /// The `--json` form: one pretty-printed array.
    ///
    /// # Errors
    ///
    /// Fails only if serialisation fails, which it cannot for these types.
    pub fn json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string_pretty(&self.sorted())?)
    }
}

/// Sort key of a rule id: `R1` < `R2` < … < `R12` < `MAP`.
fn rule_order(rule: &str) -> u32 {
    rule.strip_prefix('R')
        .and_then(|n| n.parse().ok())
        .unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r2() -> Violation {
        Violation::error(
            "R2",
            "zaamin-core",
            "forbidden crate `reqwest` via zaamin-core -> foo 1.2.0 -> reqwest 0.13.5",
        )
        .on_target("x86_64-apple-darwin")
        .with_kind("normal")
        .with_path(vec![
            "zaamin-core".to_owned(),
            "foo 1.2.0".to_owned(),
            "reqwest 0.13.5".to_owned(),
        ])
    }

    #[test]
    fn text_line_matches_the_spec_examples() {
        assert_eq!(
            r2().line(),
            "DAG-R2 zaamin-core [x86_64-apple-darwin] normal: forbidden crate `reqwest` via zaamin-core -> foo \
             1.2.0 -> reqwest 0.13.5"
        );
        let r1 = Violation::error(
            "R1",
            "nuqta-hnsw",
            "undeclared workspace edge nuqta-hnsw -> silsila-core (dev)",
        )
        .with_kind("dev");
        assert_eq!(
            r1.line(),
            "DAG-R1 nuqta-hnsw: undeclared workspace edge nuqta-hnsw -> silsila-core (dev)"
        );
        assert!(
            r2().unified_only()
                .line()
                .starts_with("warning (unified-only) DAG-R2 ")
        );
    }

    #[test]
    fn json_has_the_spec_keys() {
        let mut report = Report::default();
        report.push(r2());
        let value: serde_json::Value = serde_json::from_str(&report.json().unwrap()).unwrap();
        let first = &value[0];
        assert_eq!(first["rule"], "R2");
        assert_eq!(first["crate"], "zaamin-core");
        assert_eq!(first["target"], "x86_64-apple-darwin");
        assert_eq!(first["kind"], "normal");
        assert_eq!(first["path"][2], "reqwest 0.13.5");
        assert_eq!(first["severity"], "error");
        assert!(first["message"].as_str().unwrap().contains("reqwest"));
    }

    #[test]
    fn sorted_orders_by_rule_number_and_removes_duplicates() {
        let mut report = Report::default();
        report.push(Violation::error("R12", "a", "x"));
        report.push(Violation::error("MAP", "a", "x"));
        report.push(Violation::error("R2", "a", "x"));
        report.push(Violation::error("R2", "a", "x"));
        report.push(Violation::error("R1", "b", "x").unified_only());
        let rules: Vec<_> = report.sorted().iter().map(|v| v.rule).collect();
        assert_eq!(rules, ["R2", "R12", "MAP", "R1"]);
        assert_eq!(report.error_count(), 3);
        assert_eq!(report.warning_count(), 1);
        assert_eq!(report.lines().len(), 4);
    }
}
