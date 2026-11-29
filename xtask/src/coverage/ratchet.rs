//! The ratchet file `xtask/coverage-ratchet.toml` and its update rules (spec 11 §6.3).
//!
//! ```toml
//! # Maintained by `cargo xtask coverage ratchet`. A Ratchet crate fails when measured < floor.
//! [floors]
//! "zaamin-pg" = { lines = 91.3, commit = "1a2b3c4", date = "2026-12-01" }
//! "daromadar-types/system" = { lines = 84.0, commit = "1a2b3c4", date = "2026-12-01" }
//! ```
//!
//! A key is a crate name (the merged coverage of the whole crate, for `Ratchet` crates) or
//! `<crate>/system` (the merged coverage of that crate's `system` module files, which spec 11 §6.1
//! puts under the ratchet for every crate). Floors are percentages with one decimal. The file is
//! rejected when a key is neither (a misspelled `"zaamin-pgg"` would otherwise never be evaluated,
//! and the real `zaamin-pg` would silently have no floor), when a `reason` is blank, or when a floor
//! below 80.0 has no `reason` (only `--lower --reason` can write one).
//!
//! Rules:
//! - `cargo xtask coverage ratchet` raises a floor to `round_down(measured − 0.3, 0.1)` when that is
//!   higher, and never lowers one; a floor that `--lower` took below 80.0 keeps its `reason` while
//!   a raise leaves it below 80.0, and loses it once a raise brings it to 80.0 or more;
//! - a missing floor of an active entry is written the same way, and that first floor must be at
//!   least 80.0, otherwise nothing is written;
//! - `cargo xtask coverage ratchet --lower <entry>=<value> --reason "<text>"` is the only way down
//!   and records the reason for the milestone review.
//!
//! Values are handled in integer tenths of a percent so that comparisons are exact.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context as _, bail};
use toml_edit::{DocumentMut, InlineTable, Item, Table, Value};

use super::gates::{self, FIRST_FLOOR_MIN_TENTHS, Gate};
use super::lcov::{Attribution, Lines};

/// The ratchet file, relative to the workspace root.
pub const RATCHET_FILE: &str = "xtask/coverage-ratchet.toml";

/// The suffix that names a crate's `system` module entry.
pub const SYSTEM_SUFFIX: &str = "/system";

/// One floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Floor {
    /// The floor in tenths of a percent (`913` = 91.3 %).
    pub tenths: u64,
    /// Short commit id the measurement was taken at.
    pub commit: String,
    /// The day the floor was written, `yyyy-mm-dd`.
    pub date: String,
    /// Why the floor was lowered; only set by `--lower`.
    pub reason: Option<String>,
}

/// Every floor, keyed by entry name.
pub type Floors = BTreeMap<String, Floor>;

/// Formats tenths of a percent as `91.3`.
pub fn format_tenths(tenths: u64) -> String {
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// Parses a percentage with at most one decimal (`91.3`, `80`, `80.0`) into tenths.
///
/// # Errors
///
/// A value that is not a number from 0 to 100 with at most one decimal.
pub fn parse_tenths(text: &str) -> anyhow::Result<u64> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let valid = !whole.is_empty()
        && whole.chars().all(|c| c.is_ascii_digit())
        && fraction.len() == 1
        && fraction.chars().all(|c| c.is_ascii_digit());
    if !valid {
        bail!("`{text}` is not a percentage with at most one decimal (for example 91.3)");
    }
    let tenths = whole.parse::<u64>().context("percentage out of range")? * 10
        + u64::from(fraction.as_bytes()[0] - b'0');
    if tenths > 1_000 {
        bail!("`{text}` is above 100");
    }
    Ok(tenths)
}

/// The floor a measurement earns: `round_down(measured − 0.3, 0.1)`, in tenths.
pub fn earned_floor(lines: Lines) -> Option<u64> {
    lines.tenths().map(|t| t.saturating_sub(3))
}

/// Reads the floors from the file's text.
///
/// # Errors
///
/// Invalid TOML, a missing `[floors]` table, a key that [`is_valid_key`] rejects, an entry without a
/// valid `lines`, `commit` or `date`, a blank `reason`, or a floor below
/// [`FIRST_FLOOR_MIN_TENTHS`] without a `reason`.
pub fn parse_floors(text: &str) -> anyhow::Result<Floors> {
    let doc: DocumentMut = text
        .parse()
        .context("coverage-ratchet.toml is not valid TOML")?;
    let table = doc
        .get("floors")
        .and_then(Item::as_table_like)
        .context("coverage-ratchet.toml has no [floors] table")?;
    let mut floors = Floors::new();
    for (key, item) in table.iter() {
        if !is_valid_key(key) {
            bail!(
                "floor `{key}` is not a ratchet entry: a key is a Ratchet crate (for example \
                 `zaamin-pg`) or `<crate>/system` for a measured crate (for example \
                 `daromadar-types/system`)"
            );
        }
        let entry = item
            .as_table_like()
            .with_context(|| format!("floor `{key}` must be a table"))?;
        let lines = entry
            .get("lines")
            .and_then(Item::as_value)
            .with_context(|| format!("floor `{key}` has no `lines`"))?;
        let tenths = match lines {
            Value::Float(f) => parse_tenths(&float_text(*f.value()))?,
            Value::Integer(i) => parse_tenths(&i.value().to_string())?,
            _ => bail!("floor `{key}`: `lines` must be a number"),
        };
        let text_field = |name: &str| -> anyhow::Result<Option<String>> {
            match entry.get(name) {
                None => Ok(None),
                Some(item) => item
                    .as_str()
                    .map(|s| Some(s.to_owned()))
                    .with_context(|| format!("floor `{key}`: `{name}` must be a string")),
            }
        };
        let reason = text_field("reason")?;
        if reason.as_deref().is_some_and(|r| r.trim().is_empty()) {
            bail!("floor `{key}`: `reason` is blank; say why the floor was lowered");
        }
        if tenths < FIRST_FLOOR_MIN_TENTHS && reason.is_none() {
            bail!(
                "floor `{key}` is {} without a `reason`: a floor below {} is written only by \
                 `cargo xtask coverage ratchet --lower {key}=<value> --reason \"…\"`",
                format_tenths(tenths),
                format_tenths(FIRST_FLOOR_MIN_TENTHS)
            );
        }
        floors.insert(
            key.to_owned(),
            Floor {
                tenths,
                commit: text_field("commit")?
                    .with_context(|| format!("floor `{key}` has no `commit`"))?,
                date: text_field("date")?
                    .with_context(|| format!("floor `{key}` has no `date`"))?,
                reason,
            },
        );
    }
    Ok(floors)
}

/// A float as the shortest decimal text, so 91.3 stays "91.3".
fn float_text(value: f64) -> String {
    let text = format!("{value}");
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

/// Writes `floors` into the file's text, keeping its comments and replacing the `[floors]` table.
///
/// # Errors
///
/// When `text` is not valid TOML.
pub fn render_floors(text: &str, floors: &Floors) -> anyhow::Result<String> {
    let mut doc: DocumentMut = text
        .parse()
        .context("coverage-ratchet.toml is not valid TOML")?;
    let mut table = match doc.remove("floors") {
        Some(Item::Table(table)) => table,
        _ => Table::new(),
    };
    table.clear();
    for (key, floor) in floors {
        let mut entry = InlineTable::new();
        // Tenths divided by ten print as the shortest decimal: 913 / 10 prints as 91.3.
        let lines = floor.tenths as f64 / 10.0;
        entry.insert("lines", Value::from(lines));
        entry.insert("commit", Value::from(floor.commit.as_str()));
        entry.insert("date", Value::from(floor.date.as_str()));
        if let Some(reason) = &floor.reason {
            entry.insert("reason", Value::from(reason.as_str()));
        }
        table.insert(key, Item::Value(Value::InlineTable(entry)));
    }
    doc.insert("floors", Item::Table(table));
    Ok(doc.to_string())
}

/// One entry the merged gate evaluates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Crate name or `<crate>/system`.
    pub key: String,
    /// Measured lines (zero when the report has none).
    pub lines: Lines,
    /// True when the owning crate is active, so `ratchet` writes and raises its floor.
    pub active: bool,
}

/// The ratchet entries of a merged report, in table order: every `Ratchet` crate (its whole merged
/// coverage), and the `system` module (`<crate>/system`) of every measured crate except xtask that
/// has `system` lines in the report or a recorded floor.
pub fn entries(sums: &Attribution, floors: &Floors) -> Vec<Entry> {
    let mut out = Vec::new();
    for gate in gates::CRATES.iter().filter(|g| g.gate != Gate::None) {
        let measured = sums.get(gate.name).copied().unwrap_or_default();
        if gate.gate == Gate::Ratchet {
            out.push(Entry {
                key: gate.name.to_owned(),
                lines: measured.all(),
                active: gate.active,
            });
        }
        let key = format!("{}{SYSTEM_SUFFIX}", gate.name);
        if measured.system.found > 0 || floors.contains_key(&key) {
            out.push(Entry {
                key,
                lines: measured.system,
                active: gate.active,
            });
        }
    }
    out
}

/// True when `key` names a valid ratchet entry (a `Ratchet` crate, or any measured crate's
/// `system` module).
pub fn is_valid_key(key: &str) -> bool {
    match key.strip_suffix(SYSTEM_SUFFIX) {
        Some(name) => gates::find(name).is_some_and(|g| g.gate != Gate::None),
        None => gates::find(key).is_some_and(|g| g.gate == Gate::Ratchet),
    }
}

/// What happened to one entry in a ratchet run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A first floor was written.
    Added {
        /// Entry key.
        key: String,
        /// The new floor in tenths.
        tenths: u64,
    },
    /// An existing floor was raised.
    Raised {
        /// Entry key.
        key: String,
        /// The old floor in tenths.
        from: u64,
        /// The new floor in tenths.
        to: u64,
    },
}

/// Applies the raise rule to every active entry. Returns the new floors and the changes, or an
/// error (and no changes) when an active entry would get a first floor below 80.0 or has no data.
/// A raised floor keeps the old `reason` while it is still below [`FIRST_FLOOR_MIN_TENTHS`], so the
/// written file always passes [`parse_floors`].
///
/// # Errors
///
/// When a first floor would be below [`FIRST_FLOOR_MIN_TENTHS`] or an active entry with no floor
/// has no measured lines.
pub fn raise(
    floors: &Floors,
    entries: &[Entry],
    commit: &str,
    date: &str,
) -> anyhow::Result<(Floors, Vec<Change>)> {
    let mut next = floors.clone();
    let mut changes = Vec::new();
    let mut problems = Vec::new();
    for entry in entries.iter().filter(|e| e.active) {
        let Some(earned) = earned_floor(entry.lines) else {
            if !floors.contains_key(&entry.key) {
                problems.push(format!(
                    "{}: no measured lines, so no first floor can be written",
                    entry.key
                ));
            }
            continue;
        };
        let new_floor = Floor {
            tenths: earned,
            commit: commit.to_owned(),
            date: date.to_owned(),
            reason: None,
        };
        match floors.get(&entry.key) {
            None if earned < FIRST_FLOOR_MIN_TENTHS => problems.push(format!(
                "{}: measured {} gives a first floor of {}, below the minimum {} (spec 11 §6.3)",
                entry.key,
                entry.lines.percent(),
                format_tenths(earned),
                format_tenths(FIRST_FLOOR_MIN_TENTHS)
            )),
            None => {
                changes.push(Change::Added {
                    key: entry.key.clone(),
                    tenths: earned,
                });
                next.insert(entry.key.clone(), new_floor);
            }
            Some(old) if earned > old.tenths => {
                changes.push(Change::Raised {
                    key: entry.key.clone(),
                    from: old.tenths,
                    to: earned,
                });
                // A floor below 80.0 is valid only with the reason `--lower` recorded
                // (`parse_floors`), so the reason stays until the floor is back at 80.0.
                let reason = if earned < FIRST_FLOOR_MIN_TENTHS {
                    old.reason.clone()
                } else {
                    None
                };
                next.insert(
                    entry.key.clone(),
                    Floor {
                        reason,
                        ..new_floor
                    },
                );
            }
            Some(_) => {}
        }
    }
    if problems.is_empty() {
        Ok((next, changes))
    } else {
        bail!(
            "coverage ratchet: nothing written:\n  {}",
            problems.join("\n  ")
        )
    }
}

/// Applies `--lower <key>=<value> --reason <text>`.
///
/// # Errors
///
/// An unknown key, a key without a floor, a value that is not lower than the current floor, an
/// invalid value or an empty reason.
pub fn lower(
    floors: &Floors,
    spec: &str,
    reason: &str,
    commit: &str,
    date: &str,
) -> anyhow::Result<(Floors, u64, u64)> {
    let (key, value) = spec
        .split_once('=')
        .context("--lower takes <crate>=<value>, for example zaamin-pg=88.5")?;
    let key = key.trim();
    if !is_valid_key(key) {
        bail!("`{key}` is not a ratchet entry (a Ratchet crate or `<crate>/system`)");
    }
    if reason.trim().is_empty() {
        bail!("--lower needs a non-empty --reason for the milestone review");
    }
    let tenths = parse_tenths(value)?;
    let Some(old) = floors.get(key) else {
        bail!("`{key}` has no floor to lower; `cargo xtask coverage ratchet` writes the first one");
    };
    if tenths >= old.tenths {
        bail!(
            "{key}: {} is not below the current floor {}; floors are raised by `cargo xtask coverage ratchet`",
            format_tenths(tenths),
            format_tenths(old.tenths)
        );
    }
    let mut next = floors.clone();
    next.insert(
        key.to_owned(),
        Floor {
            tenths,
            commit: commit.to_owned(),
            date: date.to_owned(),
            reason: Some(reason.trim().to_owned()),
        },
    );
    Ok((next, old.tenths, tenths))
}

/// Reads the floors from the ratchet file under `root`; a missing file has no floors.
///
/// # Errors
///
/// An unreadable or invalid file.
pub fn load(root: &Path) -> anyhow::Result<(String, Floors)> {
    let path = root.join(RATCHET_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let floors =
                parse_floors(&text).with_context(|| format!("reading {}", path.display()))?;
            Ok((text, floors))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok((
            "# Maintained by `cargo xtask coverage ratchet`. A Ratchet crate fails when measured < floor.\n[floors]\n"
                .to_owned(),
            Floors::new(),
        )),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Converts days since 1970-01-01 to a `yyyy-mm-dd` date (proleptic Gregorian calendar; Howard
/// Hinnant's `civil_from_days`).
pub fn civil_date(days_since_epoch: i64) -> String {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coverage::lcov::CrateLines;

    const EMPTY: &str = "# Maintained by `cargo xtask coverage ratchet`. A Ratchet crate fails when measured < floor.\n[floors]\n";

    fn lines(found: u64, hit: u64) -> Lines {
        Lines { found, hit }
    }

    fn floor(tenths: u64) -> Floor {
        Floor {
            tenths,
            commit: "abc1234".to_owned(),
            date: "2026-12-01".to_owned(),
            reason: None,
        }
    }

    fn entry(key: &str, l: Lines) -> Entry {
        Entry {
            key: key.to_owned(),
            lines: l,
            active: true,
        }
    }

    /// Spec 11 §6.1/§6.3/§7.3: every active `Ratchet` crate has a floor, and so has the `system`
    /// module of every active measured crate that has one (`src/system.rs` or `src/system/`). At M0
    /// that is exactly `daromadar-types/system`, written at the milestone close.
    #[test]
    fn the_committed_ratchet_file_covers_every_active_entry() {
        let root = crate::verify::exec::workspace_root();
        let (text, floors) = load(&root).unwrap();
        assert!(text.contains("[floors]"));
        let mut missing = Vec::new();
        for gate in gates::CRATES
            .iter()
            .filter(|g| g.active && g.gate != Gate::None)
        {
            if gate.gate == Gate::Ratchet && !floors.contains_key(gate.name) {
                missing.push(gate.name.to_owned());
            }
            let dir = root.join("crates").join(gate.name).join("src");
            let has_system = dir.join("system.rs").is_file() || dir.join("system").is_dir();
            let key = format!("{}{SYSTEM_SUFFIX}", gate.name);
            if has_system && !floors.contains_key(&key) {
                missing.push(key);
            }
        }
        assert!(
            missing.is_empty(),
            "active entries without a floor: {missing:?}"
        );
        assert!(floors.contains_key("daromadar-types/system"));
        for (key, floor) in &floors {
            assert!(
                floor.tenths >= FIRST_FLOOR_MIN_TENTHS || floor.reason.is_some(),
                "{key}"
            );
        }
    }

    #[test]
    fn tenths_parse_and_format() {
        assert_eq!(parse_tenths("91.3").unwrap(), 913);
        assert_eq!(parse_tenths("80").unwrap(), 800);
        assert_eq!(parse_tenths("100.0").unwrap(), 1_000);
        for bad in ["", "91.25", "-1", "100.1", "abc", "9.x", ".5"] {
            assert!(parse_tenths(bad).is_err(), "{bad:?}");
        }
        assert_eq!(format_tenths(913), "91.3");
        assert_eq!(format_tenths(800), "80.0");
    }

    #[test]
    fn earned_floor_is_measured_minus_point_three_rounded_down() {
        assert_eq!(earned_floor(lines(1_000, 916)), Some(913));
        // 91.69 % → 91.39 → 91.3
        assert_eq!(earned_floor(lines(10_000, 9_169)), Some(913));
        assert_eq!(earned_floor(lines(10, 0)), Some(0));
        assert_eq!(earned_floor(lines(0, 0)), None);
    }

    #[test]
    fn floors_round_trip_through_the_file() {
        let mut floors = Floors::new();
        floors.insert("zaamin-pg".to_owned(), floor(913));
        let mut lowered = floor(855);
        lowered.reason = Some("flaky service".to_owned());
        floors.insert("daromadar-types/system".to_owned(), lowered);
        let text = render_floors(EMPTY, &floors).unwrap();
        assert!(text.starts_with("# Maintained by"), "{text}");
        assert!(
            text.contains(
                r#""zaamin-pg" = { lines = 91.3, commit = "abc1234", date = "2026-12-01" }"#
            ) || text.contains(
                r#"zaamin-pg = { lines = 91.3, commit = "abc1234", date = "2026-12-01" }"#
            ),
            "{text}"
        );
        assert_eq!(parse_floors(&text).unwrap(), floors);
        // Rendering again with no floors empties the table but keeps the header comment.
        let cleared = render_floors(&text, &Floors::new()).unwrap();
        assert_eq!(parse_floors(&cleared).unwrap(), Floors::new());
        assert!(cleared.starts_with("# Maintained by"));
    }

    #[test]
    fn integer_floors_are_accepted() {
        let floors = parse_floors(
            "[floors]\n\"zaamin-pg\" = { lines = 85, commit = \"c\", date = \"d\" }\n",
        )
        .unwrap();
        assert_eq!(floors["zaamin-pg"].tenths, 850);
    }

    #[test]
    fn invalid_floor_files_are_rejected() {
        for bad in [
            "not toml = = =",
            "[other]\n",
            "[floors]\nzaamin-pg = 3\n",
            "[floors]\nzaamin-pg = { commit = \"c\", date = \"d\" }\n",
            "[floors]\nzaamin-pg = { lines = \"91\", commit = \"c\", date = \"d\" }\n",
            "[floors]\nzaamin-pg = { lines = 91.25, commit = \"c\", date = \"d\" }\n",
            "[floors]\nzaamin-pg = { lines = 91.2, date = \"d\" }\n",
            "[floors]\nzaamin-pg = { lines = 91.2, commit = \"c\" }\n",
            "[floors]\nzaamin-pg = { lines = 91.2, commit = 1, date = \"d\" }\n",
            // Keys that are not ratchet entries.
            "[floors]\nx = { lines = 91.0, commit = \"c\", date = \"d\" }\n",
            "[floors]\n\"zaamin-pgg\" = { lines = 90.0, commit = \"c\", date = \"d\" }\n",
            "[floors]\nzaamin_pg = { lines = 91.0, commit = \"c\", date = \"d\" }\n",
            "[floors]\n\"xtask/system\" = { lines = 91.0, commit = \"c\", date = \"d\" }\n",
            "[floors]\ndaromadar-types = { lines = 91.0, commit = \"c\", date = \"d\" }\n",
            // A floor below 80.0 needs a reason; a reason is never blank.
            "[floors]\nzaamin-pg = { lines = 5.0, commit = \"c\", date = \"d\" }\n",
            "[floors]\nzaamin-pg = { lines = 91.0, commit = \"c\", date = \"d\", reason = \"  \" }\n",
        ] {
            assert!(parse_floors(bad).is_err(), "{bad:?}");
        }
        let err = parse_floors(
            "[floors]\n\"zaamin-pgg\" = { lines = 90.0, commit = \"c\", date = \"d\" }\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("zaamin-pgg") && err.contains("not a ratchet entry"),
            "{err}"
        );
        assert!(render_floors("= =", &Floors::new()).is_err());
    }

    #[test]
    fn a_low_floor_with_a_reason_is_accepted_and_survives_a_round_trip() {
        let floors = parse_floors(
            "[floors]\nzaamin-pg = { lines = 5.0, commit = \"c\", date = \"d\", reason = \"flaky\" }\n",
        )
        .unwrap();
        assert_eq!(floors["zaamin-pg"].tenths, 50);
        let mut start = Floors::new();
        start.insert("zaamin-pg".to_owned(), floor(913));
        let (lowered, _, _) = lower(&start, "zaamin-pg=50.0", "flaky service", "c", "d").unwrap();
        let text = render_floors(EMPTY, &lowered).unwrap();
        assert_eq!(parse_floors(&text).unwrap(), lowered);
    }

    #[test]
    fn raise_writes_first_floors_raises_and_never_lowers() {
        let mut floors = Floors::new();
        floors.insert("zaamin-pg".to_owned(), floor(900));
        floors.insert("nuqta-pg".to_owned(), floor(950));
        let measured = [
            entry("zaamin-pg", lines(1_000, 916)), // earns 91.3 > 90.0 → raised
            entry("nuqta-pg", lines(1_000, 900)),  // earns 89.7 < 95.0 → unchanged
            entry("silsila-pg", lines(1_000, 850)), // first floor 84.7
            Entry {
                active: false,
                ..entry("tijori-pg", lines(1_000, 100))
            },
        ];
        let (next, changes) = raise(&floors, &measured, "def5678", "2026-12-02").unwrap();
        assert_eq!(
            changes,
            vec![
                Change::Raised {
                    key: "zaamin-pg".to_owned(),
                    from: 900,
                    to: 913
                },
                Change::Added {
                    key: "silsila-pg".to_owned(),
                    tenths: 847
                },
            ]
        );
        assert_eq!(next["zaamin-pg"].tenths, 913);
        assert_eq!(next["zaamin-pg"].commit, "def5678");
        assert_eq!(next["nuqta-pg"], floors["nuqta-pg"]);
        assert!(
            !next.contains_key("tijori-pg"),
            "inactive entries get no floor"
        );
    }

    #[test]
    fn raise_drops_an_old_lowering_reason() {
        let mut floors = Floors::new();
        let mut lowered = floor(800);
        lowered.reason = Some("why".to_owned());
        floors.insert("zaamin-pg".to_owned(), lowered);
        let (next, _) = raise(&floors, &[entry("zaamin-pg", lines(100, 95))], "c", "d").unwrap();
        assert_eq!(next["zaamin-pg"].reason, None);
    }

    /// A raise that leaves a lowered floor below 80.0 must keep its reason: without it the written
    /// file fails `parse_floors` and every later coverage run with it.
    #[test]
    fn raise_keeps_the_lowering_reason_while_the_floor_stays_below_80() {
        let mut floors = Floors::new();
        let mut lowered = floor(500);
        lowered.reason = Some("flaky service".to_owned());
        floors.insert("zaamin-pg".to_owned(), lowered);
        // 60.4 % earns 60.1, still below 80.0.
        let (next, changes) = raise(
            &floors,
            &[entry("zaamin-pg", lines(1_000, 604))],
            "def5678",
            "2026-12-02",
        )
        .unwrap();
        assert_eq!(
            changes,
            vec![Change::Raised {
                key: "zaamin-pg".to_owned(),
                from: 500,
                to: 601
            }]
        );
        assert_eq!(next["zaamin-pg"].tenths, 601);
        assert_eq!(next["zaamin-pg"].reason.as_deref(), Some("flaky service"));
        assert_eq!(next["zaamin-pg"].commit, "def5678");
        let text = render_floors(EMPTY, &next).unwrap();
        assert_eq!(parse_floors(&text).unwrap(), next);
        // Exactly 80.0 drops the reason, and that file parses too.
        let (back, _) = raise(&next, &[entry("zaamin-pg", lines(1_000, 803))], "c", "d").unwrap();
        assert_eq!(back["zaamin-pg"].tenths, 800);
        assert_eq!(back["zaamin-pg"].reason, None);
        let text = render_floors(EMPTY, &back).unwrap();
        assert_eq!(parse_floors(&text).unwrap(), back);
    }

    #[test]
    fn first_floor_below_80_is_rejected_and_nothing_is_written() {
        let measured = [
            entry("zaamin-pg", lines(1_000, 950)),
            entry("silsila-pg", lines(1_000, 802)), // 80.2 → 79.9
        ];
        let err = raise(&Floors::new(), &measured, "c", "d").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("silsila-pg"), "{text}");
        assert!(text.contains("79.9"), "{text}");
        assert!(text.contains("nothing written"));
        // Exactly 80.3 measured gives exactly 80.0, which is accepted.
        let (next, _) = raise(
            &Floors::new(),
            &[entry("silsila-pg", lines(1_000, 803))],
            "c",
            "d",
        )
        .unwrap();
        assert_eq!(next["silsila-pg"].tenths, 800);
    }

    #[test]
    fn active_entry_without_data_and_floor_is_rejected() {
        let err = raise(&Floors::new(), &[entry("zaamin-pg", lines(0, 0))], "c", "d").unwrap_err();
        assert!(err.to_string().contains("no measured lines"));
        let mut floors = Floors::new();
        floors.insert("zaamin-pg".to_owned(), floor(900));
        assert!(raise(&floors, &[entry("zaamin-pg", lines(0, 0))], "c", "d").is_ok());
    }

    #[test]
    fn lower_needs_a_reason_an_existing_floor_and_a_lower_value() {
        let mut floors = Floors::new();
        floors.insert("zaamin-pg".to_owned(), floor(913));
        let (next, from, to) = lower(&floors, "zaamin-pg=88.5", "flaky service", "c", "d").unwrap();
        assert_eq!((from, to), (913, 885));
        assert_eq!(next["zaamin-pg"].reason.as_deref(), Some("flaky service"));
        assert!(lower(&floors, "zaamin-pg=88.5", "  ", "c", "d").is_err());
        assert!(lower(&floors, "zaamin-pg=91.3", "r", "c", "d").is_err());
        assert!(lower(&floors, "zaamin-pg=95.0", "r", "c", "d").is_err());
        assert!(lower(&floors, "silsila-pg=50.0", "r", "c", "d").is_err());
        assert!(lower(&floors, "daromadar-types=50.0", "r", "c", "d").is_err());
        assert!(lower(&floors, "zaamin-pg", "r", "c", "d").is_err());
        assert!(lower(&floors, "zaamin-pg=88.55", "r", "c", "d").is_err());
    }

    #[test]
    fn valid_keys() {
        assert!(is_valid_key("zaamin-pg"));
        assert!(is_valid_key("daromadar-types/system"));
        assert!(is_valid_key("daromadar-cli/system"));
        assert!(!is_valid_key("daromadar-types"));
        assert!(!is_valid_key("xtask/system"));
        assert!(!is_valid_key("xtask"));
        assert!(!is_valid_key("nope/system"));
    }

    #[test]
    fn entries_cover_ratchet_crates_and_measured_system_modules() {
        let mut sums = Attribution::new();
        sums.insert(
            "daromadar-types".to_owned(),
            CrateLines {
                main: lines(100, 99),
                system: lines(10, 8),
                exempt: Lines::default(),
            },
        );
        sums.insert(
            "zaamin-pg".to_owned(),
            CrateLines {
                main: lines(100, 90),
                system: lines(10, 10),
                exempt: Lines::default(),
            },
        );
        let mut floors = Floors::new();
        floors.insert("tijori-core/system".to_owned(), floor(800));
        let list = entries(&sums, &floors);
        let keys: Vec<&str> = list.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys[0], "zaamin-pg");
        assert_eq!(keys[1], "zaamin-pg/system");
        assert!(keys.contains(&"tijori-core/system"));
        assert!(keys.contains(&"daromadar-types/system"));
        assert!(!keys.contains(&"daromadar-types"));
        assert_eq!(list[0].lines, lines(110, 100));
        let types_system = list
            .iter()
            .find(|e| e.key == "daromadar-types/system")
            .unwrap();
        assert!(types_system.active);
        assert_eq!(keys.iter().filter(|k| !k.contains('/')).count(), 10);
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(-1), "1969-12-31");
        assert_eq!(civil_date(11_016), "2000-02-29");
        assert_eq!(civil_date(20_786), "2026-11-29");
        assert_eq!(civil_date(20_820), "2027-01-02");
    }

    #[test]
    fn missing_file_loads_as_empty() {
        let dir = crate::verify::exec::scratch_dir("ratchet");
        let (text, floors) = load(&dir).unwrap();
        assert!(floors.is_empty());
        assert!(parse_floors(&text).unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
