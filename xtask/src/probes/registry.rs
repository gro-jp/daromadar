//! The live-probe registry `xtask/probes.toml` (spec 11 §3.2): its data model, parsing and the
//! checks behind `cargo xtask probes list --check`.
//!
//! The file has three parts:
//! - `[groups]`: the probe groups (`C`, `M`, `X`, `A`, `API`, `H`, `K`, `S`, `E`, `T`, `CI`, `Z`) with a
//!   one-line description each;
//! - `[[probe]]`: one entry per probe (spec 11 §3.2 entry format), with the owning-spec ids it also
//!   answers in `aliases`;
//! - `[[marker]]`: one mapping per `**Probe:**` marker of `specs/*.md`
//!   (`spec = "05", contains = "<substring of the marker text>", probe = "PA-2"`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde::Deserialize;

use super::markers::{IdUse, Marker, is_probe_id};

/// Milestone labels a probe may name in `consumers`: `M0` … `M8`, `P`, or a branch name such as
/// `m6-codex` (spec 11 §3).
pub(crate) fn is_milestone_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    match bytes {
        [b'P'] => true,
        [b'M', d] => d.is_ascii_digit() && *d <= b'8',
        [b'm', d, b'-', rest @ ..] => {
            d.is_ascii_digit()
                && !rest.is_empty()
                && rest
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        }
        _ => false,
    }
}

/// The suffix of a consumer that blocks only a milestone's close: `M2:close` lets M2 start while the
/// probe is pending, but M2 cannot close until it is settled (spec 11 §3.2, decision 62). A branch
/// label never holds a `:`, so the suffix cannot be read as part of one.
pub const CLOSE_SUFFIX: &str = ":close";

/// What a consumer keeps from happening while its probe is `pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocks {
    /// A bare milestone label (`M2`): the milestone cannot start.
    Start,
    /// A label with [`CLOSE_SUFFIX`] (`M2:close`): the milestone may start but cannot close.
    Close,
}

/// The milestone label of a consumer and what it blocks; `None` when the label part is not a
/// milestone label (`is_milestone_label`).
pub fn parse_consumer(consumer: &str) -> Option<(&str, Blocks)> {
    let (label, blocks) = consumer
        .strip_suffix(CLOSE_SUFFIX)
        .map_or((consumer, Blocks::Start), |label| (label, Blocks::Close));
    is_milestone_label(label).then_some((label, blocks))
}

/// A milestone that closes through the checklist of spec 11 §7.3: `P` or `M0` … `M8` (a branch such
/// as `m6-codex` closes with its milestone).
pub fn is_milestone(label: &str) -> bool {
    is_milestone_label(label) && !label.starts_with('m')
}

/// Whether the consumer label `label` closes with `milestone`: the milestone itself, or one of its
/// branches (`m2-slice` for `M2`), because a milestone closes only after its branches merged.
fn closes_with(label: &str, milestone: &str) -> bool {
    if label == milestone {
        return true;
    }
    let Some(digit) = milestone.strip_prefix('M') else {
        return false;
    };
    label
        .strip_prefix('m')
        .and_then(|rest| rest.strip_prefix(digit))
        .is_some_and(|rest| rest.starts_with('-'))
}

/// A probe that keeps a milestone from closing ([`Registry::close_blockers`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseBlocker<'r> {
    /// The probe id.
    pub probe: &'r str,
    /// The consumer that names the milestone or one of its branches.
    pub consumer: &'r str,
    /// The probe's status: `pending`, or `not-run` for a `:close` consumer.
    pub status: Status,
}

impl fmt::Display for CloseBlocker<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (consumer `{}`) is {}",
            self.probe,
            self.consumer,
            self.status.as_str()
        )?;
        if self.status == Status::NotRun {
            f.write_str(
                ": a `:close` probe must be run before the close; leaving it out needs an owner \
                 decision that removes the consumer",
            )?;
        }
        Ok(())
    }
}

/// The parsed `xtask/probes.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    /// Group name → description.
    #[serde(default)]
    pub groups: BTreeMap<String, String>,
    /// The probe entries, in file order.
    #[serde(default, rename = "probe")]
    pub probes: Vec<Probe>,
    /// The marker mappings, in file order.
    #[serde(default, rename = "marker")]
    pub markers: Vec<MarkerMapping>,
}

/// One `[[probe]]` entry (spec 11 §3.2 "Probe entry format").
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    /// The registry id (`PC-1`, `P-CL-07`, `PZ-02-3`, …).
    pub id: String,
    /// Owning-spec ids this entry answers; one run settles the entry and every alias.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// The group (a key of `[groups]`).
    pub group: String,
    /// The spec whose table or marker defines the question (`"05"`).
    #[serde(default)]
    pub spec: String,
    /// What the probe finds out.
    #[serde(default)]
    pub question: String,
    /// How it is run.
    #[serde(default)]
    pub method: String,
    /// The vendor CLI or tool it drives (`claude`, `codex`, `agy`, `api`, `docker`, …); empty when none.
    #[serde(default)]
    pub cli: String,
    /// Function name in `xtask/src/probes/recipes.rs` (step P); empty until the recipe exists.
    #[serde(default)]
    pub recipe: String,
    /// Directory the scrubbed capture lands in; empty when the probe records no fixture.
    #[serde(default)]
    pub fixture: String,
    /// Model turns one run starts, counted against `probes run --max-turns`.
    #[serde(default)]
    pub turns: u32,
    /// `pending | confirmed | refuted | changed | not-run`.
    pub status: Status,
    /// Milestones (or milestone branches) that cannot start while this probe is `pending`; one written
    /// `<label>:close` may start but cannot close ([`parse_consumer`]).
    #[serde(default)]
    pub consumers: Vec<String>,
    /// One line, filled after the run.
    #[serde(default)]
    pub result: String,
}

/// A probe's status (spec 11 §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Not answered yet; blocks every milestone in `consumers`.
    Pending,
    /// The spec's assumption holds.
    Confirmed,
    /// The assumption is wrong; the owning spec was updated.
    Refuted,
    /// The behaviour differs in detail; the owning spec was updated.
    Changed,
    /// Deliberately not run (for example an opt-in probe the owner declined).
    NotRun,
}

impl Status {
    /// The spelling used in `probes.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::Refuted => "refuted",
            Self::Changed => "changed",
            Self::NotRun => "not-run",
        }
    }
}

/// One `[[marker]]` mapping.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkerMapping {
    /// The two-digit spec number.
    pub spec: String,
    /// A substring of the marker text (see [`super::markers`]).
    pub contains: String,
    /// The probe id or alias that answers the marker.
    pub probe: String,
}

/// One problem found by [`Registry::validate`] or [`Registry::check_specs`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Problem {
    /// Two entries share an id.
    DuplicateId {
        /// The id.
        id: String,
    },
    /// An id or alias does not have a probe-id shape.
    BadId {
        /// The entry.
        probe: String,
        /// The malformed id.
        id: String,
    },
    /// An alias is claimed by two entries, or equals another entry's id.
    AliasConflict {
        /// The alias.
        alias: String,
        /// The entries claiming it (or the entry whose id it is).
        claimed_by: Vec<String>,
    },
    /// An entry names a group missing from `[groups]`.
    UnknownGroup {
        /// The entry.
        probe: String,
        /// The group.
        group: String,
    },
    /// A consumer is not a milestone label, with or without [`CLOSE_SUFFIX`].
    BadConsumer {
        /// The entry.
        probe: String,
        /// The label.
        consumer: String,
    },
    /// A `pending` entry names no consumer, so it blocks no milestone and could be forgotten.
    PendingWithoutConsumers {
        /// The entry.
        probe: String,
    },
    /// A `[[marker]]` mapping is malformed (bad spec number, empty `contains`).
    BadMapping {
        /// The mapping's spec.
        spec: String,
        /// The mapping's substring.
        contains: String,
    },
    /// A `[[marker]]` mapping names a probe that is neither an entry nor an alias.
    UnknownProbe {
        /// The mapping's spec.
        spec: String,
        /// The mapping's substring.
        contains: String,
        /// The unknown id.
        probe: String,
    },
    /// A marker in the specs has no mapping.
    UnmappedMarker {
        /// The spec.
        spec: String,
        /// The marker's line.
        line: usize,
        /// The marker's text.
        text: String,
    },
    /// A marker is matched by mappings that resolve to different entries.
    AmbiguousMarker {
        /// The spec.
        spec: String,
        /// The marker's line.
        line: usize,
        /// The entries the mappings resolve to.
        probes: Vec<String>,
    },
    /// A mapping matches no marker (the marker was edited or removed).
    StaleMapping {
        /// The mapping's spec.
        spec: String,
        /// The mapping's substring.
        contains: String,
    },
    /// A probe id used in a spec is neither an entry nor an alias.
    UnknownIdInSpec {
        /// The spec.
        spec: String,
        /// The line.
        line: usize,
        /// The id.
        id: String,
    },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId { id } => write!(f, "duplicate probe id `{id}`"),
            Self::BadId { probe, id } => {
                write!(f, "probe `{probe}`: `{id}` is not a probe id")
            }
            Self::AliasConflict { alias, claimed_by } => write!(
                f,
                "alias `{alias}` is claimed by more than one entry: {}",
                claimed_by.join(", ")
            ),
            Self::UnknownGroup { probe, group } => {
                write!(f, "probe `{probe}`: group `{group}` is not in [groups]")
            }
            Self::BadConsumer { probe, consumer } => write!(
                f,
                "probe `{probe}`: consumer `{consumer}` is not a milestone label (M0..M8, P, mN-<branch>, each optionally with `{CLOSE_SUFFIX}`)"
            ),
            Self::PendingWithoutConsumers { probe } => write!(
                f,
                "probe `{probe}` is pending but has no consumers: name the milestone or branch that first relies on it"
            ),
            Self::BadMapping { spec, contains } => write!(
                f,
                "[[marker]] spec = \"{spec}\", contains = \"{contains}\": spec must be two digits and contains non-empty"
            ),
            Self::UnknownProbe {
                spec,
                contains,
                probe,
            } => write!(
                f,
                "[[marker]] spec = \"{spec}\", contains = \"{contains}\": probe `{probe}` is neither an entry nor an alias"
            ),
            Self::UnmappedMarker { spec, line, text } => write!(
                f,
                "spec {spec} line {line}: **Probe:** marker has no [[marker]] mapping: \"{}\"",
                preview(text)
            ),
            Self::AmbiguousMarker { spec, line, probes } => write!(
                f,
                "spec {spec} line {line}: **Probe:** marker matches mappings for different probes: {}",
                probes.join(", ")
            ),
            Self::StaleMapping { spec, contains } => write!(
                f,
                "[[marker]] spec = \"{spec}\", contains = \"{contains}\" matches no marker (edited or removed?)"
            ),
            Self::UnknownIdInSpec { spec, line, id } => write!(
                f,
                "spec {spec} line {line}: probe id `{id}` is neither an entry nor an alias of xtask/probes.toml"
            ),
        }
    }
}

/// The first 100 characters of a marker text, for messages.
fn preview(text: &str) -> String {
    let mut out: String = text.chars().take(100).collect();
    if text.chars().count() > 100 {
        out.push('…');
    }
    out
}

/// Strips a one-letter lowercase sub-item suffix (`PR-16-06b` → `PR-16-06`), if there is one.
fn base_id(id: &str) -> Option<&str> {
    let bytes = id.as_bytes();
    match bytes {
        [.., digit, letter] if digit.is_ascii_digit() && letter.is_ascii_lowercase() => {
            Some(&id[..id.len() - 1])
        }
        _ => None,
    }
}

/// An id and alias index over a [`Registry`] (see [`Registry::resolver`]).
#[derive(Debug, Clone)]
pub struct Resolver<'r> {
    map: HashMap<&'r str, &'r Probe>,
}

impl<'r> Resolver<'r> {
    /// The entry that answers `id`; see [`Registry::resolve`].
    pub fn get(&self, id: &str) -> Option<&'r Probe> {
        self.map
            .get(id)
            .or_else(|| base_id(id).and_then(|base| self.map.get(base)))
            .copied()
    }
}

impl Registry {
    /// Parses the registry text.
    ///
    /// # Errors
    ///
    /// Fails on invalid TOML, unknown keys or a wrong value type.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// The entry that answers `id`: the entry with that id, the entry listing it in `aliases`, or,
    /// for a letter-suffixed sub-item id (`PR-16-06b`) that is neither, the entry of its base id.
    pub fn resolve(&self, id: &str) -> Option<&Probe> {
        self.resolver().get(id)
    }

    /// An index from every id and alias to its entry, for many [`Registry::resolve`] lookups.
    pub fn resolver(&self) -> Resolver<'_> {
        let mut map = HashMap::with_capacity(self.probes.len() * 2);
        for probe in &self.probes {
            map.entry(probe.id.as_str()).or_insert(probe);
        }
        for probe in &self.probes {
            for alias in &probe.aliases {
                map.entry(alias.as_str()).or_insert(probe);
            }
        }
        Resolver { map }
    }

    /// Checks the registry on its own: unique ids, well-formed ids and aliases, every alias claimed
    /// once, known groups, milestone-shaped consumers, at least one consumer on every `pending` entry
    /// (spec 11 §3.2: only a consumer makes a pending probe block anything), and well-formed mappings
    /// that name known probes.
    pub fn validate(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let mut ids = BTreeSet::new();
        for probe in &self.probes {
            if !ids.insert(probe.id.as_str()) {
                problems.push(Problem::DuplicateId {
                    id: probe.id.clone(),
                });
            }
            for id in std::iter::once(&probe.id).chain(&probe.aliases) {
                if !is_probe_id(id) {
                    problems.push(Problem::BadId {
                        probe: probe.id.clone(),
                        id: id.clone(),
                    });
                }
            }
            if !self.groups.contains_key(&probe.group) {
                problems.push(Problem::UnknownGroup {
                    probe: probe.id.clone(),
                    group: probe.group.clone(),
                });
            }
            for consumer in &probe.consumers {
                if parse_consumer(consumer).is_none() {
                    problems.push(Problem::BadConsumer {
                        probe: probe.id.clone(),
                        consumer: consumer.clone(),
                    });
                }
            }
            if probe.status == Status::Pending && probe.consumers.is_empty() {
                problems.push(Problem::PendingWithoutConsumers {
                    probe: probe.id.clone(),
                });
            }
        }

        let mut claims: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for probe in &self.probes {
            for alias in &probe.aliases {
                claims.entry(alias).or_default().push(probe.id.clone());
            }
        }
        for (alias, mut claimed_by) in claims {
            if ids.contains(alias) {
                claimed_by.push(alias.to_string());
            }
            if claimed_by.len() > 1 {
                problems.push(Problem::AliasConflict {
                    alias: alias.to_string(),
                    claimed_by,
                });
            }
        }

        let resolver = self.resolver();
        for mapping in &self.markers {
            let spec_ok =
                mapping.spec.len() == 2 && mapping.spec.bytes().all(|b| b.is_ascii_digit());
            if !spec_ok || mapping.contains.trim().is_empty() {
                problems.push(Problem::BadMapping {
                    spec: mapping.spec.clone(),
                    contains: mapping.contains.clone(),
                });
            }
            if resolver.get(&mapping.probe).is_none() {
                problems.push(Problem::UnknownProbe {
                    spec: mapping.spec.clone(),
                    contains: mapping.contains.clone(),
                    probe: mapping.probe.clone(),
                });
            }
        }
        problems
    }

    /// Checks the registry against the specs: every marker matched by mappings that agree on one
    /// entry, every mapping matching at least one marker, and every probe id used in a spec
    /// resolving to an entry ([`Registry::resolve`]).
    pub fn check_specs(&self, markers: &[Marker], ids: &[IdUse]) -> Vec<Problem> {
        let resolver = self.resolver();
        let mut by_spec: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, mapping) in self.markers.iter().enumerate() {
            by_spec
                .entry(mapping.spec.as_str())
                .or_default()
                .push(index);
        }
        let mut problems = Vec::new();
        let mut used = vec![false; self.markers.len()];
        for marker in markers {
            let mut answering = BTreeSet::new();
            let mut matched = false;
            let candidates = by_spec.get(marker.spec.as_str()).into_iter().flatten();
            let hits = candidates.filter(|&&i| marker.text.contains(&self.markers[i].contains));
            for &index in hits {
                let mapping = &self.markers[index];
                matched = true;
                used[index] = true;
                let entry = resolver
                    .get(&mapping.probe)
                    .map_or(mapping.probe.as_str(), |p| p.id.as_str());
                answering.insert(entry.to_string());
            }
            if !matched {
                problems.push(Problem::UnmappedMarker {
                    spec: marker.spec.clone(),
                    line: marker.line,
                    text: marker.text.clone(),
                });
            } else if answering.len() > 1 {
                problems.push(Problem::AmbiguousMarker {
                    spec: marker.spec.clone(),
                    line: marker.line,
                    probes: answering.into_iter().collect(),
                });
            }
        }
        for (mapping, used) in self.markers.iter().zip(used) {
            if !used {
                problems.push(Problem::StaleMapping {
                    spec: mapping.spec.clone(),
                    contains: mapping.contains.clone(),
                });
            }
        }
        for id in ids {
            if resolver.get(&id.id).is_none() {
                problems.push(Problem::UnknownIdInSpec {
                    spec: id.spec.clone(),
                    line: id.line,
                    id: id.id.clone(),
                });
            }
        }
        problems
    }

    /// Milestones blocked by `pending` probes: consumer → the pending entries naming it in `consumers`
    /// (spec 11 §3.2: a milestone cannot start while a probe naming it is pending, and cannot close
    /// while one naming `<milestone>:close` is). `M2` sorts before `M2:close`.
    pub fn blocked_milestones(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut blocked: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for probe in self.probes.iter().filter(|p| p.status == Status::Pending) {
            for consumer in &probe.consumers {
                blocked.entry(consumer).or_default().push(&probe.id);
            }
        }
        blocked
    }

    /// The pending probes that name `consumer`: for a milestone label the ones that block its start
    /// (empty when it may start), for `<label>:close` the ones that block only its close.
    pub fn blockers_of(&self, consumer: &str) -> Vec<&str> {
        self.blocked_milestones()
            .remove(consumer)
            .unwrap_or_default()
    }

    /// `:close` consumers whose probe is `not-run`: consumer → those entries. Such a probe still keeps
    /// the milestone from closing, because a `:close` probe must be run ([`Registry::close_blockers`]).
    pub fn unrun_close_probes(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut unrun: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for probe in self.probes.iter().filter(|p| p.status == Status::NotRun) {
            for consumer in &probe.consumers {
                if matches!(parse_consumer(consumer), Some((_, Blocks::Close))) {
                    unrun.entry(consumer).or_default().push(&probe.id);
                }
            }
        }
        unrun
    }

    /// The probes that keep `milestone` (`P`, `M0` … `M8`) from closing, in file order (spec 11 §7.3
    /// item 5, decision 62). A probe blocks the close when a consumer names the milestone or one of its
    /// branches ([`closes_with`]) and the probe is `pending`, whether the consumer blocks the start or
    /// only the close; a `:close` consumer also blocks while the probe is `not-run`, because such a
    /// probe must actually be run (the owner, 2026-12-04). `confirmed`, `refuted` and `changed` never
    /// block: a `refuted` or `changed` result has updated its owning spec.
    pub fn close_blockers(&self, milestone: &str) -> Vec<CloseBlocker<'_>> {
        let mut blockers = Vec::new();
        for probe in &self.probes {
            for consumer in &probe.consumers {
                let Some((label, blocks)) = parse_consumer(consumer) else {
                    continue;
                };
                let blocking = match probe.status {
                    Status::Pending => true,
                    Status::NotRun => blocks == Blocks::Close,
                    Status::Confirmed | Status::Refuted | Status::Changed => false,
                };
                if blocking && closes_with(label, milestone) {
                    blockers.push(CloseBlocker {
                        probe: &probe.id,
                        consumer,
                        status: probe.status,
                    });
                }
            }
        }
        blockers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = r#"
[groups]
C = "Claude"
S = "sandbox"
Z = "unowned markers"

[[probe]]
id = "PC-7"
aliases = ["P-CL-05"]
group = "C"
cli = "claude"
turns = 1
status = "pending"
consumers = ["M2"]

[[probe]]
id = "PR-16-06"
group = "C"
status = "confirmed"
consumers = ["M2"]

[[probe]]
id = "PR-16-01"
group = "C"
status = "pending"
consumers = ["M2", "m6-codex"]

[[probe]]
id = "PR-16-01b"
group = "C"
status = "pending"
consumers = ["m6-agy"]

[[probe]]
id = "PZ-02-1"
group = "Z"
status = "not-run"

[[marker]]
spec = "05"
contains = "P-CL-05"
probe = "P-CL-05"

[[marker]]
spec = "02"
contains = "the resolve URL form"
probe = "PZ-02-1"
"#;

    fn registry() -> Registry {
        Registry::parse(REGISTRY).unwrap()
    }

    fn marker(spec: &str, line: usize, text: &str) -> Marker {
        Marker {
            spec: spec.to_string(),
            line,
            text: text.to_string(),
        }
    }

    fn id_use(spec: &str, id: &str) -> IdUse {
        IdUse {
            spec: spec.to_string(),
            line: 1,
            id: id.to_string(),
        }
    }

    #[test]
    fn parses_the_entry_format_of_spec_11() {
        let r = registry();
        assert_eq!(r.probes.len(), 5);
        assert_eq!(r.markers.len(), 2);
        let pc7 = &r.probes[0];
        assert_eq!(pc7.aliases, ["P-CL-05"]);
        assert_eq!(pc7.turns, 1);
        assert_eq!(pc7.status, Status::Pending);
        assert_eq!(r.probes[4].status, Status::NotRun);
        assert_eq!(Status::NotRun.as_str(), "not-run");
        assert!(r.validate().is_empty(), "{:?}", r.validate());
    }

    #[test]
    fn unknown_keys_and_statuses_are_rejected() {
        assert!(
            Registry::parse("[[probe]]\nid = \"PC-1\"\ngroup = \"C\"\nstatus = \"done\"\n")
                .is_err()
        );
        assert!(
            Registry::parse(
                "[[probe]]\nid = \"PC-1\"\ngroup = \"C\"\nstatus = \"pending\"\nturn = 1\n"
            )
            .is_err()
        );
        assert!(Registry::parse("[[mark]]\nspec = \"05\"\n").is_err());
    }

    #[test]
    fn resolve_by_id_alias_and_letter_suffix() {
        let r = registry();
        assert_eq!(r.resolve("PC-7").unwrap().id, "PC-7");
        assert_eq!(r.resolve("P-CL-05").unwrap().id, "PC-7");
        // A sub-item that is not its own row resolves to its base entry …
        assert_eq!(r.resolve("PR-16-06e").unwrap().id, "PR-16-06");
        // … but a suffixed id with its own entry resolves to that entry.
        assert_eq!(r.resolve("PR-16-01b").unwrap().id, "PR-16-01b");
        assert!(r.resolve("PR-16-07b").is_none());
        assert!(r.resolve("PC-8").is_none());
        assert_eq!(base_id("PC-7"), None);
        assert_eq!(base_id("PR-16-06b"), Some("PR-16-06"));
        assert_eq!(base_id("b"), None);
    }

    #[test]
    fn marker_without_mapping_fails() {
        let r = registry();
        let problems = r.check_specs(
            &[
                marker("05", 10, "P-CL-05 (entry PC-7). Two turns"),
                marker("02", 20, "the resolve URL form serves bytes"),
                marker("03", 30, "redb durability"),
            ],
            &[],
        );
        assert_eq!(
            problems,
            [Problem::UnmappedMarker {
                spec: "03".to_string(),
                line: 30,
                text: "redb durability".to_string()
            }]
        );
        assert!(problems[0].to_string().contains("no [[marker]] mapping"));
    }

    #[test]
    fn mapping_only_matches_its_own_spec() {
        let r = registry();
        let problems = r.check_specs(&[marker("08", 1, "P-CL-05 again")], &[]);
        assert!(problems.contains(&Problem::UnmappedMarker {
            spec: "08".to_string(),
            line: 1,
            text: "P-CL-05 again".to_string()
        }));
    }

    #[test]
    fn mapping_to_unknown_probe_fails() {
        let mut r = registry();
        r.markers.push(MarkerMapping {
            spec: "05".to_string(),
            contains: "x".to_string(),
            probe: "PA-99".to_string(),
        });
        assert!(r.validate().contains(&Problem::UnknownProbe {
            spec: "05".to_string(),
            contains: "x".to_string(),
            probe: "PA-99".to_string()
        }));
    }

    #[test]
    fn stale_and_malformed_mappings_fail() {
        let mut r = registry();
        r.markers.push(MarkerMapping {
            spec: "5".to_string(),
            contains: " ".to_string(),
            probe: "PC-7".to_string(),
        });
        assert!(
            r.validate()
                .iter()
                .any(|p| matches!(p, Problem::BadMapping { .. }))
        );
        let problems = r.check_specs(&[marker("05", 1, "P-CL-05")], &[]);
        assert!(problems.contains(&Problem::StaleMapping {
            spec: "02".to_string(),
            contains: "the resolve URL form".to_string()
        }));
    }

    #[test]
    fn marker_matched_for_two_different_probes_is_ambiguous() {
        let mut r = registry();
        r.markers.push(MarkerMapping {
            spec: "05".to_string(),
            contains: "Two turns".to_string(),
            probe: "PR-16-06".to_string(),
        });
        let problems = r.check_specs(
            &[
                marker("05", 4, "P-CL-05 Two turns"),
                marker("02", 5, "the resolve URL form"),
            ],
            &[],
        );
        assert_eq!(
            problems,
            [Problem::AmbiguousMarker {
                spec: "05".to_string(),
                line: 4,
                probes: vec!["PC-7".to_string(), "PR-16-06".to_string()]
            }]
        );
        // Two mappings that agree on one entry are fine.
        r.markers.pop();
        r.markers.push(MarkerMapping {
            spec: "05".to_string(),
            contains: "Two turns".to_string(),
            probe: "PC-7".to_string(),
        });
        assert!(
            r.check_specs(
                &[
                    marker("05", 4, "P-CL-05 Two turns"),
                    marker("02", 5, "the resolve URL form")
                ],
                &[]
            )
            .is_empty()
        );
    }

    #[test]
    fn id_used_in_a_spec_must_be_an_entry_or_alias() {
        let r = registry();
        let markers = [
            marker("05", 1, "P-CL-05"),
            marker("02", 2, "the resolve URL form"),
        ];
        let ids = [
            id_use("11", "PC-7"),
            id_use("05", "P-CL-05"),
            id_use("16", "PR-16-06b"),
            id_use("16", "PR-16-01b"),
            id_use("05", "P-CL-99"),
        ];
        assert_eq!(
            r.check_specs(&markers, &ids),
            [Problem::UnknownIdInSpec {
                spec: "05".to_string(),
                line: 1,
                id: "P-CL-99".to_string()
            }]
        );
    }

    #[test]
    fn alias_claimed_by_two_entries_fails() {
        let mut r = registry();
        r.probes[1].aliases.push("P-CL-05".to_string());
        assert!(r.validate().contains(&Problem::AliasConflict {
            alias: "P-CL-05".to_string(),
            claimed_by: vec!["PC-7".to_string(), "PR-16-06".to_string()]
        }));
    }

    #[test]
    fn alias_equal_to_an_entry_id_fails() {
        let mut r = registry();
        r.probes[0].aliases.push("PR-16-06".to_string());
        assert!(r.validate().iter().any(|p| matches!(
            p,
            Problem::AliasConflict { alias, .. } if alias == "PR-16-06"
        )));
    }

    #[test]
    fn duplicate_ids_bad_ids_groups_and_consumers_fail() {
        let mut r = registry();
        let mut copy = r.probes[0].clone();
        copy.aliases.clear();
        copy.group = "Q".to_string();
        copy.consumers = vec!["M9".to_string(), "later".to_string()];
        r.probes.push(copy);
        r.probes[1].aliases.push("not an id".to_string());
        let problems = r.validate();
        assert!(problems.contains(&Problem::DuplicateId {
            id: "PC-7".to_string()
        }));
        assert!(problems.contains(&Problem::UnknownGroup {
            probe: "PC-7".to_string(),
            group: "Q".to_string()
        }));
        assert!(problems.contains(&Problem::BadConsumer {
            probe: "PC-7".to_string(),
            consumer: "M9".to_string()
        }));
        assert!(problems.contains(&Problem::BadConsumer {
            probe: "PC-7".to_string(),
            consumer: "later".to_string()
        }));
        assert!(problems.contains(&Problem::BadId {
            probe: "PR-16-06".to_string(),
            id: "not an id".to_string()
        }));
        for p in &problems {
            assert!(!p.to_string().is_empty());
        }
    }

    #[test]
    fn pending_entry_without_consumers_fails() {
        let mut r = registry();
        r.probes[3].consumers.clear(); // PR-16-01b, pending
        r.probes[4].consumers.clear(); // PZ-02-1, not-run: no consumer needed
        let problems = r.validate();
        assert_eq!(
            problems,
            [Problem::PendingWithoutConsumers {
                probe: "PR-16-01b".to_string()
            }]
        );
        for p in &problems {
            assert!(!p.to_string().is_empty());
        }
    }

    #[test]
    fn milestone_labels() {
        for ok in ["M0", "M8", "P", "m6-codex", "m3-nuqta-core", "m7-ops"] {
            assert!(is_milestone_label(ok), "{ok}");
        }
        for bad in ["M9", "M", "m6", "m6-", "m6-Codex", "p", "M10", ""] {
            assert!(!is_milestone_label(bad), "{bad}");
        }
    }

    #[test]
    fn consumer_labels_block_the_start_or_only_the_close() {
        assert_eq!(parse_consumer("M2"), Some(("M2", Blocks::Start)));
        assert_eq!(parse_consumer("M2:close"), Some(("M2", Blocks::Close)));
        assert_eq!(parse_consumer("P:close"), Some(("P", Blocks::Close)));
        assert_eq!(
            parse_consumer("m6-codex:close"),
            Some(("m6-codex", Blocks::Close))
        );
        // Without the `:` it is an ordinary branch name.
        assert_eq!(
            parse_consumer("m6-codex-close"),
            Some(("m6-codex-close", Blocks::Start))
        );
        for bad in [
            "M9:close",
            ":close",
            "M2:Close",
            "M2:close:close",
            "M2 close",
            "M2:",
        ] {
            assert_eq!(parse_consumer(bad), None, "{bad}");
        }
        let mut r = registry();
        r.probes[0].consumers = vec!["M9:close".to_string()];
        assert!(r.validate().contains(&Problem::BadConsumer {
            probe: "PC-7".to_string(),
            consumer: "M9:close".to_string()
        }));
    }

    #[test]
    fn a_close_consumer_lets_the_milestone_start_but_not_close() {
        let mut r = registry();
        r.probes[0].consumers = vec!["M2:close".to_string()]; // PC-7, pending
        assert!(r.validate().is_empty(), "{:?}", r.validate());
        assert_eq!(r.blockers_of("M2"), ["PR-16-01"]);
        assert_eq!(r.blockers_of("M2:close"), ["PC-7"]);
        let keys: Vec<&str> = r.blocked_milestones().into_keys().collect();
        assert_eq!(keys, ["M2", "M2:close", "m6-agy", "m6-codex"]);
        r.probes[0].status = Status::Confirmed;
        assert!(r.blockers_of("M2:close").is_empty());
    }

    #[test]
    fn milestones_that_close_by_the_checklist() {
        for ok in ["P", "M0", "M2", "M8"] {
            assert!(is_milestone(ok), "{ok}");
        }
        for bad in ["m2-slice", "M2:close", "M9", "m2", "", "p"] {
            assert!(!is_milestone(bad), "{bad}");
        }
        assert!(closes_with("M2", "M2"));
        assert!(closes_with("m2-slice", "M2"));
        assert!(!closes_with("m3-nuqta-core", "M2"));
        assert!(!closes_with("M3", "M2"));
        assert!(!closes_with("m2-slice", "P"));
        assert!(!closes_with("M2", "m2-slice"));
    }

    /// A close is blocked by every pending probe that names the milestone or one of its branches, as a
    /// start or a close consumer, and by a `:close` probe that is `not-run` (spec 11 §7.3 item 5).
    #[test]
    fn pending_or_unrun_close_probes_block_the_close() {
        let mut r = registry();
        // PC-7 pending M2 (start), PR-16-01 pending M2 and m6-codex: both block M2's close.
        let ids = |r: &Registry, m: &str| -> Vec<String> {
            r.close_blockers(m)
                .iter()
                .map(|b| format!("{}:{}:{}", b.probe, b.consumer, b.status.as_str()))
                .collect()
        };
        assert_eq!(ids(&r, "M2"), ["PC-7:M2:pending", "PR-16-01:M2:pending"]);
        // m6-codex and m6-agy are branches of M6.
        assert_eq!(
            ids(&r, "M6"),
            ["PR-16-01:m6-codex:pending", "PR-16-01b:m6-agy:pending"]
        );
        assert!(r.close_blockers("M5").is_empty());

        // A `:close` consumer blocks while pending and while not-run; a start consumer only while pending.
        r.probes[0].consumers = vec!["M2:close".to_string()];
        r.probes[2].consumers = vec!["m2-slice:close".to_string()];
        r.probes[3].consumers = vec!["M2".to_string()];
        r.probes[3].status = Status::NotRun;
        assert_eq!(
            ids(&r, "M2"),
            ["PC-7:M2:close:pending", "PR-16-01:m2-slice:close:pending"]
        );
        r.probes[0].status = Status::NotRun;
        let blockers = r.close_blockers("M2");
        assert_eq!(blockers[0].status, Status::NotRun);
        assert!(
            blockers[0].to_string().contains("must be run"),
            "{}",
            blockers[0]
        );
        assert_eq!(
            r.unrun_close_probes().into_iter().collect::<Vec<_>>(),
            [("M2:close", vec!["PC-7"])]
        );
        // Settled results unblock it.
        for status in [Status::Confirmed, Status::Refuted, Status::Changed] {
            r.probes[0].status = status;
            r.probes[2].status = status;
            assert!(r.close_blockers("M2").is_empty(), "{status:?}");
        }
        assert!(r.unrun_close_probes().is_empty());
    }

    #[test]
    fn pending_probe_blocks_the_milestones_in_consumers() {
        let mut r = registry();
        assert_eq!(r.blockers_of("M2"), ["PC-7", "PR-16-01"]);
        assert_eq!(r.blockers_of("m6-codex"), ["PR-16-01"]);
        assert_eq!(r.blockers_of("m6-agy"), ["PR-16-01b"]);
        assert!(r.blockers_of("M5").is_empty());
        // Settling the probes unblocks the milestones.
        r.probes[0].status = Status::Confirmed;
        r.probes[2].status = Status::Refuted;
        r.probes[3].status = Status::NotRun;
        assert!(r.blockers_of("M2").is_empty());
        assert!(r.blocked_milestones().is_empty());
    }

    #[test]
    fn problem_messages_name_the_location() {
        let p = Problem::UnmappedMarker {
            spec: "05".to_string(),
            line: 7,
            text: "x".repeat(150),
        };
        let text = p.to_string();
        assert!(text.contains("spec 05 line 7"));
        assert!(text.ends_with("…\""));
    }
}
