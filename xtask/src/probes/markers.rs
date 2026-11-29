//! Reading `specs/*.md`: the `**Probe:**` markers and the probe ids each spec uses (spec 11 §3.2).
//!
//! A *marker* is every occurrence of the literal `**Probe:**` that is not inside inline code (an
//! occurrence directly preceded by a backtick, as in the sentence "greps for `**Probe:**`", is a
//! mention, not a marker). Its *text* is what follows the marker up to the next marker on the same
//! line or the end of the line; for a marker outside a table row whose line ends without a further
//! marker, the next line is appended when it continues the paragraph (it is not blank and does not
//! start a table row, heading or code fence). A marker that ends its table cell (nothing but `|`
//! follows it) takes the cell's text before the marker instead. Whitespace is collapsed to single
//! spaces. A
//! `[[marker]]` mapping matches a marker when its `spec` equals the marker's spec number and its
//! `contains` is a substring of the marker's text.

use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Context;
use regex::Regex;

/// The literal that starts a probe marker in the specs.
pub const MARKER: &str = "**Probe:**";

/// Every probe-id shape the specs use: spec 11's `PC-1` … `PE-1`, the owning specs' `P-CL-01`,
/// `P-SBX-21`, `P-BROWSER-BACK-1`, spec 16's `PR-16-01b`, the toolchain and CI checks `T-1`, `CI-1`,
/// and the registry's own `PZ-<spec>-<n>`. A one-letter lowercase suffix names a sub-item. The word
/// boundaries are ASCII ones (`(?-u:\b)`): ids are ASCII, and Unicode boundaries would keep the regex
/// engine off its fast path on the non-ASCII spec text.
pub const PROBE_ID_PATTERN: &str = r"(?-u:\b)(?:P-[A-Z]+(?:-[A-Z]+)*-[0-9]+[a-z]?|PR-16-[0-9]+[a-z]?|P[CMXAHKSE]-[0-9]+[a-z]?|PZ-[0-9]{2}-[0-9]+|T-[0-9]+|CI-[0-9]+)(?-u:\b)";

#[allow(clippy::expect_used)] // constant patterns; covered by the unit tests
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("marker patterns are valid regexes")
}

static PROBE_ID_RE: LazyLock<Regex> = LazyLock::new(|| re(PROBE_ID_PATTERN));
static PROBE_ID_FULL_RE: LazyLock<Regex> =
    LazyLock::new(|| re(&format!("^(?:{PROBE_ID_PATTERN})$")));
// Literal searches go through the regex crate (an optimised dependency) rather than `str::find`,
// whose generic searcher is compiled at xtask's own opt-level 0; the specs are several megabytes.
static MARKER_RE: LazyLock<Regex> = LazyLock::new(|| re(&regex::escape(MARKER)));
static NEWLINE_RE: LazyLock<Regex> = LazyLock::new(|| re("\n"));

/// Byte offsets of the line starts of a text, for mapping match positions to lines.
#[derive(Debug)]
struct LineIndex<'t> {
    text: &'t str,
    starts: Vec<usize>,
}

impl<'t> LineIndex<'t> {
    fn new(text: &'t str) -> Self {
        let mut starts = vec![0];
        starts.extend(NEWLINE_RE.find_iter(text).map(|m| m.end()));
        Self { text, starts }
    }

    /// The 0-based line holding byte `pos`.
    fn line_of(&self, pos: usize) -> usize {
        self.starts.partition_point(|&start| start <= pos) - 1
    }

    /// Line `index` without its line ending, or `None` past the end.
    fn line(&self, index: usize) -> Option<&'t str> {
        let start = *self.starts.get(index)?;
        let end = self
            .starts
            .get(index + 1)
            .map_or(self.text.len(), |next| next - 1);
        let line = self.text.get(start..end)?;
        Some(line.strip_suffix('\r').unwrap_or(line))
    }
}

/// One spec file: its two-digit number (`"05"`), file name and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecText {
    /// The two-digit spec number, from the file name (`05-PROVIDERS-AND-ROUTING.md` → `"05"`).
    pub spec: String,
    /// The file name, for messages.
    pub file: String,
    /// The whole Markdown text.
    pub text: String,
}

/// One `**Probe:**` marker found in a spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// The spec number.
    pub spec: String,
    /// 1-based line of the marker.
    pub line: usize,
    /// The marker's text (see the module documentation), whitespace collapsed.
    pub text: String,
}

/// One probe id used somewhere in a spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdUse {
    /// The spec number.
    pub spec: String,
    /// 1-based line.
    pub line: usize,
    /// The id as written (`P-CL-05`, `PR-16-06b`, …).
    pub id: String,
}

/// Whether `id` has the shape of a probe id (the whole string matches [`PROBE_ID_PATTERN`]).
pub fn is_probe_id(id: &str) -> bool {
    PROBE_ID_FULL_RE.is_match(id)
}

/// Every marker and every probe-id use of one spec, in file order. Builds the line index once for
/// both scans; [`markers`] and [`probe_ids`] are the single-purpose forms.
pub fn scan(spec: &SpecText) -> (Vec<Marker>, Vec<IdUse>) {
    let index = LineIndex::new(&spec.text);
    (markers_with(spec, &index), probe_ids_with(spec, &index))
}

/// Every marker of one spec, in file order.
pub fn markers(spec: &SpecText) -> Vec<Marker> {
    markers_with(spec, &LineIndex::new(&spec.text))
}

fn markers_with(spec: &SpecText, index: &LineIndex<'_>) -> Vec<Marker> {
    let mut found = Vec::new();
    for hit in MARKER_RE.find_iter(&spec.text) {
        let line_no = index.line_of(hit.start());
        let Some(line) = index.line(line_no) else {
            continue;
        };
        let at = hit.start() - index.starts[line_no];
        let after = at + MARKER.len();
        if line[..at].ends_with('`') {
            continue; // inline-code mention, not a marker
        }
        let rest = &line[after..];
        let mut text = match MARKER_RE.find(rest) {
            Some(next) => rest[..next.start()].to_string(),
            None => {
                let mut text = rest.to_string();
                let is_table_row = line.trim_start().starts_with('|');
                if !is_table_row
                    && let Some(next_line) = index.line(line_no + 1)
                    && continues_paragraph(next_line)
                {
                    let cut = MARKER_RE
                        .find(next_line)
                        .map_or(next_line.len(), |m| m.start());
                    text.push(' ');
                    text.push_str(&next_line[..cut]);
                }
                text
            }
        };
        if text
            .trim_matches(|c: char| c == '|' || c.is_whitespace())
            .is_empty()
        {
            // A marker that ends its table cell: the cell's text before the marker describes it.
            let cell_start = line[..at].rfind('|').map_or(0, |i| i + 1);
            text = line[cell_start..at].to_string();
        }
        found.push(Marker {
            spec: spec.spec.clone(),
            line: line_no + 1,
            text: collapse_whitespace(&text),
        });
    }
    found
}

/// Whether a line continues the paragraph above it.
fn continues_paragraph(line: &str) -> bool {
    let trimmed = line.trim_start();
    !trimmed.is_empty()
        && !trimmed.starts_with('|')
        && !trimmed.starts_with('#')
        && !trimmed.starts_with("```")
}

/// Collapses every run of whitespace to one space and trims both ends.
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every probe id used in one spec, in file order (duplicates included).
pub fn probe_ids(spec: &SpecText) -> Vec<IdUse> {
    probe_ids_with(spec, &LineIndex::new(&spec.text))
}

fn probe_ids_with(spec: &SpecText, index: &LineIndex<'_>) -> Vec<IdUse> {
    PROBE_ID_RE
        .find_iter(&spec.text)
        .map(|m| IdUse {
            spec: spec.spec.clone(),
            line: index.line_of(m.start()) + 1,
            id: m.as_str().to_string(),
        })
        .collect()
}

/// Reads every `NN-*.md` file of `dir`, sorted by file name.
///
/// # Errors
///
/// Fails when the directory or a file cannot be read.
pub fn load_specs(dir: &Path) -> anyhow::Result<Vec<SpecText>> {
    let mut specs = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let Some(file) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(number) = spec_number(file) else {
            continue;
        };
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        specs.push(SpecText {
            spec: number.to_string(),
            file: file.to_string(),
            text,
        });
    }
    specs.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(specs)
}

/// The spec number of a file name `NN-<name>.md`, or `None` for any other file.
fn spec_number(file: &str) -> Option<&str> {
    let number = file.get(..2)?;
    let valid = number.bytes().all(|b| b.is_ascii_digit())
        && file[2..].starts_with('-')
        && file.ends_with(".md");
    valid.then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str) -> SpecText {
        SpecText {
            spec: "05".to_string(),
            file: "05-TEST.md".to_string(),
            text: text.to_string(),
        }
    }

    #[test]
    fn marker_text_runs_to_the_end_of_the_line_and_joins_the_next() {
        let s = spec("intro **Probe:** the resolve URL form serves\nthe exact bytes.\n\nnext");
        let found = markers(&s);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 1);
        assert_eq!(
            found[0].text,
            "the resolve URL form serves the exact bytes."
        );
    }

    #[test]
    fn two_markers_on_one_line_split_there() {
        let s = spec("a **Probe:** (T-1) one; **Probe:** (T-2) two\nmore\n");
        let found = markers(&s);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].text, "(T-1) one;");
        assert_eq!(found[1].text, "(T-2) two more");
    }

    #[test]
    fn table_rows_do_not_join_the_next_line() {
        let s = spec("| redis | 1 | **Probe:** tokio feature name |\n| redb | 5 | x |\n");
        assert_eq!(markers(&s)[0].text, "tokio feature name |");
    }

    #[test]
    fn marker_ending_its_cell_takes_the_text_before_it() {
        let s = spec("| `codex` | thread id; equality with the resume id is a **Probe:** |\n");
        assert_eq!(
            markers(&s)[0].text,
            "thread id; equality with the resume id is a"
        );
        let s = spec("**Probe:**\n");
        assert_eq!(markers(&s)[0].text, "");
    }

    #[test]
    fn continuation_stops_at_blank_lines_headings_tables_fences_and_markers() {
        for next in ["", "# heading", "| a | b |", "```toml", "  ## sub"] {
            let s = spec(&format!("x **Probe:** first\n{next}\n"));
            assert_eq!(markers(&s)[0].text, "first", "next line {next:?}");
        }
        let s = spec("x **Probe:** first\nsecond **Probe:** third\n");
        let found = markers(&s);
        assert_eq!(found[0].text, "first second");
        assert_eq!(found[1].text, "third");
    }

    #[test]
    fn inline_code_mentions_are_not_markers() {
        let s = spec("greps `specs/*.md` for `**Probe:**`. Every hit maps.\n");
        assert!(markers(&s).is_empty());
    }

    #[test]
    fn ids_of_every_shape_are_found() {
        let s = spec(
            "PC-1 = P-CL-01, P-CL-03; PR-16-06b and PR-16-01 … 03; P-BROWSER-BACK-1; (T-4) CI-2; \
             PZ-05-12; P-API-02..04; PE-1\n",
        );
        let ids: Vec<String> = probe_ids(&s).into_iter().map(|u| u.id).collect();
        assert_eq!(
            ids,
            [
                "PC-1",
                "P-CL-01",
                "P-CL-03",
                "PR-16-06b",
                "PR-16-01",
                "P-BROWSER-BACK-1",
                "T-4",
                "CI-2",
                "PZ-05-12",
                "P-API-02",
                "PE-1"
            ]
        );
    }

    #[test]
    fn non_ids_are_not_found() {
        let s = spec(
            "the PR-16-* table, P-CL-* ids, `#[doc = \"Probe: P-USAGE-n\"]`, RT-VLT-3/4, UTF-8, \
             GPT-4, SEC-LOCK-01, INV-06\n",
        );
        assert!(probe_ids(&s).is_empty(), "{:?}", probe_ids(&s));
    }

    #[test]
    fn id_shape_check_is_anchored() {
        assert!(is_probe_id("PC-1"));
        assert!(is_probe_id("PR-16-01b"));
        assert!(is_probe_id("PZ-00-3"));
        assert!(!is_probe_id("xPC-1"));
        assert!(!is_probe_id("PC-1 "));
        assert!(!is_probe_id("PZ-0-3"));
        assert!(!is_probe_id("pc-1"));
    }

    #[test]
    fn line_index_maps_positions_to_lines() {
        let text = "ab\r\ncd\n\nef";
        let index = LineIndex::new(text);
        assert_eq!(index.line(0), Some("ab"));
        assert_eq!(index.line(1), Some("cd"));
        assert_eq!(index.line(2), Some(""));
        assert_eq!(index.line(3), Some("ef"));
        assert_eq!(index.line(4), None);
        assert_eq!(index.line_of(0), 0);
        assert_eq!(index.line_of(4), 1);
        assert_eq!(index.line_of(8), 3);
        let s = spec("one\ntwo PC-1\nthree **Probe:** x\n");
        assert_eq!(probe_ids(&s)[0].line, 2);
        assert_eq!(markers(&s)[0].line, 3);
    }

    #[test]
    fn spec_numbers_come_from_file_names() {
        assert_eq!(spec_number("05-PROVIDERS-AND-ROUTING.md"), Some("05"));
        assert_eq!(spec_number("README.md"), None);
        assert_eq!(spec_number("5-X.md"), None);
        assert_eq!(spec_number("05-X.txt"), None);
        assert_eq!(spec_number("05"), None);
    }

    #[test]
    fn scan_equals_the_two_single_purpose_scans() {
        let s = spec("a **Probe:** P-CL-05 check\n\n| x | PC-7 **Probe:** |\n");
        assert_eq!(scan(&s), (markers(&s), probe_ids(&s)));
        assert_eq!(scan(&s).0.len(), 2);
    }

    #[test]
    fn the_real_specs_load_and_contain_markers() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../specs");
        let specs = load_specs(&dir).unwrap();
        assert!(specs.len() >= 17);
        assert!(specs.windows(2).all(|w| w[0].file < w[1].file));
        let total: usize = specs.iter().map(|s| markers(s).len()).sum();
        assert!(total > 100, "only {total} markers found");
    }
}
