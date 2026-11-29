//! A small reader for the JUnit XML reports that cargo-nextest writes (`[profile.<p>.junit]` in
//! `.config/nextest.toml`, spec 11 §5.2).
//!
//! xtask has no XML dependency, and the report is a simple, machine-written document, so this module
//! scans the tags itself. It understands exactly what nextest emits:
//!
//! ```xml
//! <testsuites name="nextest-run" tests="25" failures="0" errors="0" time="0.139">
//!   <testsuite name="xtask" tests="25" ...>
//!     <testcase name="coverage::tests::boundary" classname="xtask" time="0.053"/>
//!     <testcase name="..." classname="xtask" time="0.010"><failure .../><system-out>…</system-out></testcase>
//!   </testsuite>
//! </testsuites>
//! ```
//!
//! `classname` is nextest's binary id (`xtask`, `nuqta-embed::integration`), `name` the test path
//! inside that binary, `time` seconds with millisecond precision. A test case with a `<failure>` or
//! `<error>` child failed, one with `<skipped>` was skipped, any other one passed (a flaky test that
//! passed on retry carries only `<flakyFailure>` children and counts as passed). Comments, the XML
//! declaration and CDATA sections are skipped; attribute values are entity-decoded.

use std::time::Duration;

use anyhow::{Context as _, bail};

/// The outcome of one test case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// No failure, error or skipped child.
    Passed,
    /// A `<failure>` or `<error>` child.
    Failed,
    /// A `<skipped>` child.
    Skipped,
}

/// One `<testcase>` element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestCase {
    /// nextest's binary id (the `classname` attribute, falling back to the enclosing suite name).
    pub binary: String,
    /// The test path inside the binary (`module::tests::name`).
    pub name: String,
    /// The test's duration, if the report records one.
    pub time: Option<Duration>,
    /// Passed, failed or skipped.
    pub outcome: Outcome,
}

impl TestCase {
    /// `<binary> <name>`, the way nextest prints a test.
    pub fn full_name(&self) -> String {
        format!("{} {}", self.binary, self.name)
    }
}

/// A parsed report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Wall-clock time of the whole run (the `time` attribute of `<testsuites>`).
    pub total: Option<Duration>,
    /// Every test case, in document order.
    pub cases: Vec<TestCase>,
}

/// Parses a nextest JUnit report.
///
/// # Errors
///
/// Malformed markup (an unterminated tag, comment or CDATA section, a `<testcase>` without a
/// `name`) or an unparsable `time` value.
pub fn parse(xml: &str) -> anyhow::Result<Report> {
    let mut report = Report::default();
    let mut suite = String::new();
    // The test case currently open (between `<testcase …>` and `</testcase>`).
    let mut open: Option<TestCase> = None;
    let mut rest = xml;

    while let Some(start) = rest.find('<') {
        rest = &rest[start..];
        if let Some(after) = rest.strip_prefix("<!--") {
            let end = after.find("-->").context("unterminated XML comment")?;
            rest = &after[end + 3..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let end = after.find("]]>").context("unterminated CDATA section")?;
            rest = &after[end + 3..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("<?") {
            let end = after.find("?>").context("unterminated XML declaration")?;
            rest = &after[end + 2..];
            continue;
        }
        let tag_len = tag_length(rest).context("unterminated XML tag")?;
        let tag = Tag::parse(&rest[1..tag_len - 1])?;
        rest = &rest[tag_len..];

        match (tag.closing, tag.name.as_str()) {
            (false, "testsuites") => {
                if let Some(time) = tag.attr("time") {
                    report.total = Some(parse_seconds(&time)?);
                }
            }
            (false, "testsuite") => suite = tag.attr("name").unwrap_or_default(),
            (false, "testcase") => {
                if let Some(previous) = open.take() {
                    report.cases.push(previous);
                }
                let name = tag.attr("name").context("<testcase> without a name")?;
                let time = tag.attr("time").map(|t| parse_seconds(&t)).transpose()?;
                let case = TestCase {
                    binary: tag.attr("classname").unwrap_or_else(|| suite.clone()),
                    name,
                    time,
                    outcome: Outcome::Passed,
                };
                if tag.self_closing {
                    report.cases.push(case);
                } else {
                    open = Some(case);
                }
            }
            (false, "failure" | "error") => {
                if let Some(case) = open.as_mut() {
                    case.outcome = Outcome::Failed;
                }
            }
            (false, "skipped") => {
                if let Some(case) = open.as_mut().filter(|c| c.outcome == Outcome::Passed) {
                    case.outcome = Outcome::Skipped;
                }
            }
            (true, "testcase") => {
                if let Some(case) = open.take() {
                    report.cases.push(case);
                }
            }
            _ => {}
        }
    }
    if let Some(case) = open.take() {
        report.cases.push(case);
    }
    Ok(report)
}

/// The length of the tag starting at `text[0] == '<'`, up to and including its `>`, honouring
/// quoted attribute values (which may contain `>`).
fn tag_length(text: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (index, c) in text.char_indices().skip(1) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(index + 1),
            (None, _) => {}
        }
    }
    None
}

/// A start, end or self-closing tag with its attributes.
#[derive(Debug)]
struct Tag {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: Vec<(String, String)>,
}

impl Tag {
    /// Parses the inside of `<…>`.
    fn parse(inner: &str) -> anyhow::Result<Self> {
        let (closing, inner) = match inner.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, inner),
        };
        let (self_closing, inner) = match inner.trim_end().strip_suffix('/') {
            Some(rest) => (true, rest),
            None => (false, inner),
        };
        let inner = inner.trim();
        let name_end = inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inner.len());
        let name = inner[..name_end].to_owned();
        let mut attrs = Vec::new();
        let mut rest = inner[name_end..].trim_start();
        while !rest.is_empty() {
            let eq = rest
                .find('=')
                .with_context(|| format!("attribute without a value in <{name}>"))?;
            let key = rest[..eq].trim().to_owned();
            let after = rest[eq + 1..].trim_start();
            let quote = after
                .chars()
                .next()
                .filter(|c| *c == '"' || *c == '\'')
                .with_context(|| format!("unquoted attribute `{key}` in <{name}>"))?;
            let body = &after[1..];
            let end = body
                .find(quote)
                .with_context(|| format!("unterminated attribute `{key}` in <{name}>"))?;
            attrs.push((key, decode_entities(&body[..end])));
            rest = body[end + 1..].trim_start();
        }
        Ok(Self {
            name,
            closing,
            self_closing,
            attrs,
        })
    }

    fn attr(&self, key: &str) -> Option<String> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }
}

/// Decodes the five predefined XML entities and numeric character references. Unknown entities are
/// kept as written.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest.find(';') else {
            break;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .map(|hex| u32::from_str_radix(hex, 16))
                .or_else(|| entity.strip_prefix('#').map(str::parse::<u32>))
                .and_then(Result::ok)
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parses a JUnit `time` value (decimal seconds, for example `0.101`) exactly, without going
/// through floating point, so that a test of exactly 100 ms is never read as 100.000001 ms.
///
/// # Errors
///
/// A value that is not a non-negative decimal number.
pub fn parse_seconds(text: &str) -> anyhow::Result<Duration> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits_only = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if whole.is_empty() && fraction.is_empty() || !digits_only(whole) || !digits_only(fraction) {
        bail!("`{text}` is not a duration in seconds");
    }
    let secs: u64 = if whole.is_empty() {
        0
    } else {
        whole
            .parse()
            .with_context(|| format!("`{text}` is out of range"))?
    };
    // Nanoseconds from the first nine fraction digits; further digits are below 1 ns and dropped.
    let mut nanos: u32 = 0;
    for (position, digit) in fraction.chars().take(9).enumerate() {
        let value = digit.to_digit(10).unwrap_or(0);
        let exponent = u32::try_from(8 - position).unwrap_or(0);
        nanos += value * 10u32.pow(exponent);
    }
    Ok(Duration::new(secs, nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="4" skipped="1" failures="1" errors="0" time="1.250">
    <!-- a comment with <testcase name="fake"/> inside -->
    <testsuite name="xtask" tests="3" skipped="1" errors="0" failures="1">
        <testcase name="a::fast" classname="xtask" time="0.010"/>
        <testcase name="a::fails" classname="xtask" time="0.020">
            <failure message="boom" type="test failure">assertion &lt;failed&gt;</failure>
            <system-out><![CDATA[<testcase name="not-a-case"/>]]></system-out>
        </testcase>
        <testcase name="a::skipped" classname="xtask" time="0.000"><skipped/></testcase>
    </testsuite>
    <testsuite name="nuqta-embed::integration" tests="1">
        <testcase name="models::q &amp; a" time="2.5"><flakyFailure message="retry"/></testcase>
    </testsuite>
</testsuites>
"#;

    #[test]
    fn parses_cases_outcomes_and_total() {
        let report = parse(SAMPLE).unwrap();
        assert_eq!(report.total, Some(Duration::from_millis(1250)));
        let summary: Vec<(String, Outcome, Option<Duration>)> = report
            .cases
            .iter()
            .map(|c| (c.full_name(), c.outcome, c.time))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "xtask a::fast".to_owned(),
                    Outcome::Passed,
                    Some(Duration::from_millis(10))
                ),
                (
                    "xtask a::fails".to_owned(),
                    Outcome::Failed,
                    Some(Duration::from_millis(20))
                ),
                (
                    "xtask a::skipped".to_owned(),
                    Outcome::Skipped,
                    Some(Duration::ZERO)
                ),
                (
                    "nuqta-embed::integration models::q & a".to_owned(),
                    Outcome::Passed,
                    Some(Duration::from_millis(2500))
                ),
            ]
        );
    }

    #[test]
    fn seconds_are_parsed_exactly() {
        assert_eq!(parse_seconds("0.100").unwrap(), Duration::from_millis(100));
        assert_eq!(parse_seconds("0.101").unwrap(), Duration::from_millis(101));
        assert_eq!(parse_seconds("3").unwrap(), Duration::from_secs(3));
        assert_eq!(parse_seconds(".5").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_seconds("2.").unwrap(), Duration::from_secs(2));
        assert_eq!(
            parse_seconds("0.0000000019").unwrap(),
            Duration::from_nanos(1)
        );
        for bad in ["", ".", "-1", "1e-3", "abc", "1.2.3"] {
            assert!(parse_seconds(bad).is_err(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn entities_are_decoded() {
        assert_eq!(
            decode_entities("a &lt;b&gt; &amp; &quot;c&quot; &apos;"),
            "a <b> & \"c\" '"
        );
        assert_eq!(decode_entities("&#65;&#x42;&#X43;"), "ABC");
        assert_eq!(decode_entities("&unknown; & tail"), "&unknown; & tail");
        assert_eq!(decode_entities("dangling &amp"), "dangling &amp");
    }

    #[test]
    fn quoted_gt_does_not_end_a_tag() {
        let report =
            parse(r#"<testsuites><testcase name="a>b" classname='x' time="0.001"/></testsuites>"#)
                .unwrap();
        assert_eq!(report.cases[0].name, "a>b");
        assert_eq!(report.cases[0].binary, "x");
        assert_eq!(report.total, None);
    }

    #[test]
    fn unclosed_testcase_is_still_reported() {
        let report = parse(r#"<testsuite name="s"><testcase name="t"><error/>"#).unwrap();
        assert_eq!(report.cases.len(), 1);
        assert_eq!(report.cases[0].binary, "s");
        assert_eq!(report.cases[0].outcome, Outcome::Failed);
        assert_eq!(report.cases[0].time, None);
    }

    #[test]
    fn malformed_markup_is_an_error() {
        for bad in [
            "<testsuites",
            "<!-- never closed",
            "<![CDATA[ never closed",
            "<?xml never closed",
            "<testcase/>",
            "<testcase name=unquoted/>",
            "<testcase name/>",
            r#"<testcase name="x" time="slow"/>"#,
            r#"<testcase name="x/>"#,
        ] {
            assert!(parse(bad).is_err(), "{bad:?} must not parse");
        }
    }
}
