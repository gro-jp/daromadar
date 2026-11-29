//! LCOV parsing and per-crate attribution (spec 11 §6.3, spec 00 §9.2).
//!
//! `cargo llvm-cov report --lcov` writes one record per source file:
//!
//! ```text
//! SF:/abs/path/crates/daromadar-types/src/ids.rs
//! DA:12,3
//! …
//! LF:120
//! LH:117
//! end_of_record
//! ```
//!
//! Each record is attributed to the crate whose `crates/<name>/src/` directory contains its `SF:`
//! path, and the `LF` (lines found) and `LH` (lines hit) values are summed per crate, split into the
//! crate's ordinary files, its `system` module files and the exempt files of
//! [`super::gates::COVERAGE_EXEMPT_FILES`]. Files outside any `crates/<name>/src/` (xtask, tests,
//! dependencies) are not attributed. A record without `LF`/`LH` counts its `DA` lines instead. A
//! record with more lines hit than found is malformed and fails the parse.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context as _, bail};

use super::gates;

/// Lines found and lines hit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Lines {
    /// Instrumented lines (`LF`).
    pub found: u64,
    /// Lines executed at least once (`LH`).
    pub hit: u64,
}

impl Lines {
    /// Adds another count to this one.
    pub fn add(&mut self, other: Self) {
        self.found += other.found;
        self.hit += other.hit;
    }

    /// The sum of two counts.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            found: self.found + other.found,
            hit: self.hit + other.hit,
        }
    }

    /// Coverage in hundredths of a percent, rounded down (`9499` = 94.99 %); `None` without lines.
    pub fn basis_points(self) -> Option<u64> {
        (self.found > 0).then(|| self.hit.min(self.found) * 10_000 / self.found)
    }

    /// Coverage in tenths of a percent, rounded down (`913` = 91.3 %); `None` without lines.
    pub fn tenths(self) -> Option<u64> {
        (self.found > 0).then(|| self.hit.min(self.found) * 1_000 / self.found)
    }

    /// True when coverage is at least `tenths` tenths of a percent, computed exactly in integers
    /// (`hit / found >= tenths / 1000`). False without lines. Like [`Self::tenths`], it counts at
    /// most `found` hit lines, so the two always agree ([`parse`] rejects `LH` above `LF`).
    pub fn at_least(self, tenths: u64) -> bool {
        self.found > 0 && self.hit.min(self.found) * 1_000 >= tenths * self.found
    }

    /// Coverage as `97.24%` (two decimals, rounded down), or `-` without lines.
    pub fn percent(self) -> String {
        self.basis_points().map_or_else(
            || "-".to_owned(),
            |bp| format!("{}.{:02}%", bp / 100, bp % 100),
        )
    }
}

/// One `SF:` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    /// The `SF:` path as written in the report.
    pub path: String,
    /// The record's line counts.
    pub lines: Lines,
}

/// Parses an LCOV document.
///
/// # Errors
///
/// A record that is not terminated, a data line outside a record, an unparsable number, or a
/// record that claims more lines hit than found (`LH` above `LF`), which would otherwise count as
/// more than 100 % covered.
pub fn parse(text: &str) -> anyhow::Result<Vec<FileRecord>> {
    let mut records = Vec::new();
    let mut open: Option<OpenRecord> = None;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        let at = || format!("LCOV line {}", index + 1);
        if line.is_empty() || line.starts_with("TN:") {
            continue;
        }
        if let Some(path) = line.strip_prefix("SF:") {
            if open.is_some() {
                bail!("{}: SF before end_of_record", at());
            }
            open = Some(OpenRecord::new(path));
            continue;
        }
        if line == "end_of_record" {
            let record = open
                .take()
                .with_context(|| format!("{}: end_of_record without SF", at()))?;
            records.push(record.finish().with_context(at)?);
            continue;
        }
        let Some(record) = open.as_mut() else {
            bail!("{}: `{line}` outside a record", at());
        };
        if let Some(value) = line.strip_prefix("LF:") {
            record.lf = Some(number(value).with_context(at)?);
        } else if let Some(value) = line.strip_prefix("LH:") {
            record.lh = Some(number(value).with_context(at)?);
        } else if let Some(value) = line.strip_prefix("DA:") {
            let mut fields = value.split(',');
            let _line_no = fields.next();
            let count = fields
                .next()
                .with_context(|| format!("{}: DA without a count", at()))?;
            record.da.found += 1;
            if number(count).with_context(at)? > 0 {
                record.da.hit += 1;
            }
        }
        // FN, FNDA, FNF, FNH, BRDA, BRF, BRH: function and branch data, not used by the line gates.
    }
    if let Some(record) = open {
        bail!("LCOV record for {} has no end_of_record", record.path);
    }
    Ok(records)
}

/// A record between `SF:` and `end_of_record`.
struct OpenRecord {
    path: String,
    lf: Option<u64>,
    lh: Option<u64>,
    /// Counted from `DA:` lines, used when `LF`/`LH` are absent.
    da: Lines,
}

impl OpenRecord {
    fn new(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            lf: None,
            lh: None,
            da: Lines::default(),
        }
    }

    /// The finished record.
    ///
    /// # Errors
    ///
    /// When more lines are hit than found: a malformed report must fail the gate, not pass it.
    fn finish(self) -> anyhow::Result<FileRecord> {
        let lines = Lines {
            found: self.lf.unwrap_or(self.da.found),
            hit: self.lh.unwrap_or(self.da.hit),
        };
        if lines.hit > lines.found {
            bail!(
                "LCOV record for {} has {} lines hit (LH) but only {} found (LF)",
                self.path,
                lines.hit,
                lines.found
            );
        }
        Ok(FileRecord {
            path: self.path,
            lines,
        })
    }
}

fn number(text: &str) -> anyhow::Result<u64> {
    text.trim()
        .parse()
        .with_context(|| format!("`{text}` is not a count"))
}

/// One crate's coverage, split by file class.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CrateLines {
    /// Ordinary source files: everything that is neither a `system` module nor exempt.
    pub main: Lines,
    /// `src/system.rs` and `src/system/**` (excluded from `Fast95`, measured in the merged report).
    pub system: Lines,
    /// Files of `COVERAGE_EXEMPT_FILES` (excluded from `Fast95`).
    pub exempt: Lines,
}

impl CrateLines {
    /// Every file of the crate (the merged report's crate total).
    pub fn all(self) -> Lines {
        self.main.plus(self.system).plus(self.exempt)
    }
}

/// Per-crate sums, keyed by crate name. Crates without any record are absent.
pub type Attribution = BTreeMap<String, CrateLines>;

/// Attributes every record to its crate (see the module documentation).
///
/// `root` is the workspace root; `SF:` paths under it are made relative first. A path from another
/// checkout (for example a report produced on CI) is matched by its last `crates/<known>/src/`
/// component sequence instead.
pub fn attribute(records: &[FileRecord], root: &Path) -> Attribution {
    let mut sums = Attribution::new();
    for record in records {
        let Some((crate_name, in_crate)) = locate(&record.path, root) else {
            continue;
        };
        let entry = sums.entry(crate_name.clone()).or_default();
        let workspace_relative = format!("crates/{crate_name}/{in_crate}");
        if gates::is_exempt(&workspace_relative) {
            entry.exempt.add(record.lines);
        } else if gates::is_system(&in_crate) {
            entry.system.add(record.lines);
        } else {
            entry.main.add(record.lines);
        }
    }
    sums
}

/// Finds the crate of an `SF:` path: `(crate name, path relative to the crate directory)`, where
/// the relative path starts with `src/`.
fn locate(sf_path: &str, root: &Path) -> Option<(String, String)> {
    let normalised = sf_path.replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    let root = root.trim_end_matches('/');
    let relative = normalised
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(&normalised);
    let components: Vec<&str> = relative.split('/').filter(|c| !c.is_empty()).collect();
    // The last `crates/<known crate>/src/…` window, so a checkout that itself lives under a
    // directory named `crates` still resolves to the inner workspace crate.
    let start = (0..components.len().saturating_sub(3)).rev().find(|&i| {
        components[i] == "crates"
            && components[i + 2] == "src"
            && gates::find(components[i + 1]).is_some()
    })?;
    let crate_name = components[start + 1].to_owned();
    let in_crate = components[start + 2..].join("/");
    Some((crate_name, in_crate))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const ROOT: &str = "/work/daromadar";

    fn record(path: &str, found: u64, hit: u64) -> String {
        format!("SF:{path}\nDA:1,1\nLF:{found}\nLH:{hit}\nend_of_record\n")
    }

    #[test]
    fn lines_arithmetic_and_formatting() {
        let l = Lines {
            found: 10_000,
            hit: 9_499,
        };
        assert_eq!(l.basis_points(), Some(9_499));
        assert_eq!(l.percent(), "94.99%");
        assert_eq!(l.tenths(), Some(949));
        assert!(!l.at_least(950));
        let l = Lines {
            found: 10_000,
            hit: 9_500,
        };
        assert!(l.at_least(950));
        assert_eq!(l.percent(), "95.00%");
        assert_eq!(Lines::default().percent(), "-");
        assert_eq!(Lines::default().tenths(), None);
        assert!(!Lines::default().at_least(0));
        let mut sum = Lines { found: 1, hit: 1 };
        sum.add(Lines { found: 3, hit: 0 });
        assert_eq!(sum, Lines { found: 4, hit: 1 });
        assert_eq!(sum.plus(sum), Lines { found: 8, hit: 2 });
    }

    #[test]
    fn parses_records_with_and_without_totals() {
        let text = "TN:\nSF:/a.rs\nFN:1,f\nFNDA:1,f\nDA:1,1\nDA:2,0\nDA:3,7\nLF:3\nLH:2\nend_of_record\n\
                    SF:/b.rs\nDA:1,0\nDA:2,5\nBRF:0\nend_of_record\n";
        let records = parse(text).unwrap();
        assert_eq!(
            records,
            vec![
                FileRecord {
                    path: "/a.rs".to_owned(),
                    lines: Lines { found: 3, hit: 2 },
                },
                FileRecord {
                    path: "/b.rs".to_owned(),
                    lines: Lines { found: 2, hit: 1 },
                },
            ]
        );
    }

    #[test]
    fn malformed_lcov_is_rejected() {
        for bad in [
            "SF:/a.rs\nLF:1\n",
            "end_of_record\n",
            "LF:3\n",
            "SF:/a.rs\nSF:/b.rs\n",
            "SF:/a.rs\nLF:x\nend_of_record\n",
            "SF:/a.rs\nDA:1\nend_of_record\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} must not parse");
        }
    }

    /// `LH` above `LF` would pass any gate (`at_least` used to compare the raw values); the record
    /// is rejected instead, naming the file, wherever the two counts come from.
    #[test]
    fn more_lines_hit_than_found_is_rejected() {
        for bad in [
            "SF:/a.rs\nLF:10\nLH:11\nend_of_record\n",
            "SF:/a.rs\nLF:0\nLH:1\nend_of_record\n",
            // LF given, LH counted from DA lines.
            "SF:/a.rs\nDA:1,1\nDA:2,1\nLF:1\nend_of_record\n",
            // LH given, LF counted from DA lines.
            "SF:/a.rs\nDA:1,0\nLH:2\nend_of_record\n",
        ] {
            let err = format!("{:#}", parse(bad).unwrap_err());
            assert!(
                err.contains("/a.rs") && err.contains("lines hit (LH)"),
                "{bad:?}: {err}"
            );
        }
        // Exactly all lines hit is fine.
        assert_eq!(
            parse("SF:/a.rs\nLF:3\nLH:3\nend_of_record\n").unwrap()[0].lines,
            Lines { found: 3, hit: 3 }
        );
        // Every coverage method of `Lines` counts at most `found` hit lines.
        let over = Lines { found: 10, hit: 20 };
        assert_eq!(over.tenths(), Some(1_000));
        assert!(over.at_least(1_000));
        assert!(!over.at_least(1_001));
    }

    #[test]
    fn attribution_by_crate_with_nested_paths_system_and_exempt_files() {
        let text = [
            record(
                &format!("{ROOT}/crates/daromadar-types/src/lib.rs"),
                100,
                90,
            ),
            record(
                &format!("{ROOT}/crates/daromadar-types/src/canon/encode.rs"),
                100,
                100,
            ),
            record(
                &format!("{ROOT}/crates/daromadar-types/src/system.rs"),
                50,
                0,
            ),
            record(
                &format!("{ROOT}/crates/daromadar-types/src/system/clock.rs"),
                10,
                5,
            ),
            record(
                &format!("{ROOT}/crates/nuqta-embed/src/candle_bert.rs"),
                40,
                0,
            ),
            record(
                &format!("{ROOT}/crates/nuqta-embed/src/static_embedder.rs"),
                60,
                0,
            ),
            record(&format!("{ROOT}/crates/nuqta-embed/src/hash.rs"), 20, 20),
            record(
                &format!("{ROOT}/crates/nuqta-embed/tests/support/mod.rs"),
                9,
                9,
            ),
            record(&format!("{ROOT}/xtask/src/lib.rs"), 500, 1),
            record(
                "/home/u/.cargo/registry/src/x/crates/serde/src/lib.rs",
                7,
                7,
            ),
            record(&format!("{ROOT}/crates/not-a-member/src/lib.rs"), 3, 3),
        ]
        .concat();
        let sums = attribute(&parse(&text).unwrap(), &PathBuf::from(ROOT));
        assert_eq!(sums.len(), 2, "{sums:?}");
        let types = sums["daromadar-types"];
        assert_eq!(
            types.main,
            Lines {
                found: 200,
                hit: 190
            }
        );
        assert_eq!(types.system, Lines { found: 60, hit: 5 });
        assert_eq!(types.exempt, Lines::default());
        assert_eq!(
            types.all(),
            Lines {
                found: 260,
                hit: 195
            }
        );
        let embed = sums["nuqta-embed"];
        assert_eq!(embed.main, Lines { found: 20, hit: 20 });
        assert_eq!(embed.exempt, Lines { found: 100, hit: 0 });
    }

    #[test]
    fn paths_from_another_checkout_still_resolve() {
        let text = record(
            "/home/runner/work/daromadar/daromadar/crates/zaamin-core/src/journal.rs",
            10,
            10,
        ) + &record(r"C:\w\crates\zaamin-core\src\lib.rs", 2, 1)
            + &record("crates/zaamin-core/src/timer.rs", 4, 4)
            + &record(
                "/x/crates/zaamin-core/src/crates/zaamin-pg/src/odd.rs",
                1,
                1,
            );
        let sums = attribute(&parse(&text).unwrap(), Path::new(ROOT));
        // The last window wins: the odd nested path counts for zaamin-pg.
        assert_eq!(sums["zaamin-core"].main, Lines { found: 16, hit: 15 });
        assert_eq!(sums["zaamin-pg"].main, Lines { found: 1, hit: 1 });
    }

    #[test]
    fn root_with_trailing_slash() {
        let text = record(&format!("{ROOT}/crates/tijori-core/src/system/os.rs"), 4, 4);
        let sums = attribute(&parse(&text).unwrap(), Path::new("/work/daromadar/"));
        assert_eq!(sums["tijori-core"].system, Lines { found: 4, hit: 4 });
    }
}
