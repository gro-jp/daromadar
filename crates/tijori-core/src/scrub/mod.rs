//! The stream scrubber (spec 04 §12): an Aho-Corasick set over every current secret value in raw, base64 (three
//! alignments, two alphabets), percent and JSON forms, plus host-registered ephemeral values; a stateful stream with
//! a `longest − 1` holdback; per-session scoped sets for short values; and leak-scan matchers.
//!
//! Defence in depth, not a guarantee (§12.6): values under 8 bytes, other encodings, split values and paraphrases
//! are not caught, and the automaton keeps plaintext patterns in heap memory while armed (N8).

mod leak;
mod scoped;
mod variants;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use aho_corasick::{AhoCorasick, MatchKind};
use arc_swap::ArcSwap;
use zeroize::Zeroizing;

pub use leak::{LeakMatch, LeakMatcher};
pub use scoped::{ScopedId, ScopedScrubber, ScopedStream};
pub use variants::ScrubForm;

use crate::events::VaultEvent;
use crate::ids::{Handle, ScopeId};
use crate::inject::{Clock, VaultObserver};
use crate::secret::SecretString;

/// Scrubber limits (spec 04 §12.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubConfig {
    /// Global minimum value length (never below 8).
    pub min_len: usize,
    /// Most patterns in the global set.
    pub max_patterns: usize,
    /// Values longer than this contribute 256-byte raw windows.
    pub long_value_threshold: usize,
    /// How long values of superseded versions stay in the set.
    pub retain_superseded_ms: i64,
    /// Scoped minimum (never below 4).
    pub scoped_min_len: usize,
    /// Scoped maximum.
    pub scoped_max_len: usize,
    /// Live patterns per scoped set.
    pub scoped_max_patterns: usize,
}

impl Default for ScrubConfig {
    fn default() -> Self {
        ScrubConfig {
            min_len: 8,
            max_patterns: 200_000,
            long_value_threshold: 1024,
            retain_superseded_ms: 86_400_000,
            scoped_min_len: 4,
            scoped_max_len: 1024,
            scoped_max_patterns: 64,
        }
    }
}

impl ScrubConfig {
    fn min_len(&self) -> usize {
        self.min_len.max(8)
    }

    fn scoped_min_len(&self) -> usize {
        self.scoped_min_len.max(4)
    }
}

/// How often one label matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubHit {
    /// A handle, `ephemeral:<label>` or `scoped:<label>`.
    pub label: String,
    /// Number of replacements.
    pub count: u32,
}

/// Output of a one-shot scrub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubOutput {
    /// The scrubbed bytes.
    pub bytes: Vec<u8>,
    /// Hits by label.
    pub hits: Vec<ScrubHit>,
}

/// Id of a registered ephemeral value.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EphemeralId(u64);

/// One immutable global pattern set.
pub(crate) struct ScrubSet {
    ac: Option<AhoCorasick>,
    labels: Vec<Arc<str>>,
    longest: usize,
    generation: u64,
    next_expiry: i64,
}

impl std::fmt::Debug for ScrubSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ScrubSet {{ generation: {}, patterns: {} }}",
            self.generation,
            self.labels.len()
        )
    }
}

impl ScrubSet {
    fn empty() -> Self {
        ScrubSet {
            ac: None,
            labels: Vec::new(),
            longest: 0,
            generation: 0,
            next_expiry: i64::MAX,
        }
    }

    /// Matches `(start, end, label)` in `hay`, leftmost-longest, non-overlapping.
    fn matches<'a>(
        &'a self,
        hay: &'a [u8],
    ) -> impl Iterator<Item = (usize, usize, &'a Arc<str>)> + 'a {
        self.ac
            .iter()
            .flat_map(move |ac| ac.find_iter(hay))
            .map(move |m| (m.start(), m.end(), &self.labels[m.pattern().as_usize()]))
    }
}

/// Accumulates hits by label.
#[derive(Debug, Default)]
#[cfg_attr(test, derive(Clone))]
pub(crate) struct Hits(BTreeMap<Arc<str>, u32>);

impl Hits {
    fn add(&mut self, label: &Arc<str>) {
        match self.0.get_mut(label) {
            Some(n) => *n = n.saturating_add(1),
            None => {
                self.0.insert(label.clone(), 1);
            }
        }
    }

    fn merge(&mut self, other: Vec<ScrubHit>) {
        for h in other {
            let n = self.0.entry(Arc::from(h.label)).or_insert(0);
            *n = n.saturating_add(h.count);
        }
    }

    fn into_vec(self) -> Vec<ScrubHit> {
        self.0
            .into_iter()
            .map(|(label, count)| ScrubHit {
                label: label.to_string(),
                count,
            })
            .collect()
    }
}

fn marker(out: &mut Vec<u8>, label: &str) {
    out.extend_from_slice(b"[REDACTED:");
    out.extend_from_slice(label.as_bytes());
    out.push(b']');
}

struct Ephemeral {
    label: String,
    value: SecretString,
    expires_at_ms: i64,
}

struct Superseded {
    label: String,
    value: Zeroizing<Vec<u8>>,
    expires_at_ms: i64,
}

#[derive(Default)]
struct Sources {
    armed: bool,
    vault: BTreeMap<(ScopeId, Handle), Vec<Zeroizing<Vec<u8>>>>,
    superseded: Vec<Superseded>,
    ephemeral: BTreeMap<u64, Ephemeral>,
    next_ephemeral: u64,
    generation: u64,
}

struct Inner {
    clock: Arc<dyn Clock>,
    observer: Arc<dyn VaultObserver>,
    cfg: ScrubConfig,
    set: ArcSwap<ScrubSet>,
    src: Mutex<Sources>,
}

/// The global scrubber. Clones share one set; a rebuild swaps a new set in, and streams pick it up at their next
/// `push`.
#[derive(Clone)]
pub struct Scrubber {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Scrubber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.inner.set.load();
        write!(f, "Scrubber {{ armed: {}, set: {s:?} }}", self.armed())
    }
}

/// Valid ephemeral and scoped labels: `^[a-z0-9][a-z0-9:._-]{0,95}$`.
pub(crate) fn valid_label(label: &str) -> bool {
    let b = label.as_bytes();
    !b.is_empty()
        && b.len() <= 96
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|&c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b':' | b'.' | b'_' | b'-')
        })
}

fn sanitize_label(label: &str) -> String {
    let mut s: String = label
        .chars()
        .take(96)
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, ':' | '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit()) {
        s.insert(0, 'x');
        s.truncate(96);
    }
    s
}

impl Scrubber {
    /// A new, unarmed scrubber.
    pub fn new(clock: Arc<dyn Clock>, observer: Arc<dyn VaultObserver>, cfg: ScrubConfig) -> Self {
        Scrubber {
            inner: Arc::new(Inner {
                clock,
                observer,
                cfg,
                set: ArcSwap::from_pointee(ScrubSet::empty()),
                src: Mutex::new(Sources::default()),
            }),
        }
    }

    fn src(&self) -> MutexGuard<'_, Sources> {
        self.inner
            .src
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn config(&self) -> &ScrubConfig {
        &self.inner.cfg
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.inner.clock.now_ms()
    }

    /// False before the first unseal and after `SealMode::Full`.
    pub fn armed(&self) -> bool {
        self.src().armed
    }

    /// Generation of the current global set.
    pub fn generation(&self) -> u64 {
        self.inner.set.load().generation
    }

    /// Patterns in the current global set.
    pub fn pattern_count(&self) -> usize {
        self.inner.set.load().labels.len()
    }

    /// The current set, rebuilt first if a superseded or ephemeral value has expired.
    pub(crate) fn current(&self) -> Arc<ScrubSet> {
        let set = self.inner.set.load_full();
        if set.next_expiry <= self.now_ms() {
            let mut src = self.src();
            self.rebuild_locked(&mut src);
            return self.inner.set.load_full();
        }
        set
    }

    /// Rebuilds the set from the sources, dropping expired values.
    fn rebuild_locked(&self, src: &mut Sources) {
        let now = self.now_ms();
        let cfg = &self.inner.cfg;
        src.superseded.retain(|s| s.expires_at_ms > now);
        src.ephemeral.retain(|_, e| e.expires_at_ms > now);
        let mut patterns: Vec<Zeroizing<Vec<u8>>> = Vec::new();
        let mut labels: Vec<Arc<str>> = Vec::new();
        let mut skipped = 0usize;
        let mut seen = std::collections::BTreeSet::new();
        let mut add = |label: &Arc<str>,
                       value: &[u8],
                       patterns: &mut Vec<Zeroizing<Vec<u8>>>,
                       labels: &mut Vec<Arc<str>>| {
            if value.len() < cfg.min_len() {
                skipped += 1;
                return;
            }
            for (_, v) in variants::forms(value, cfg.min_len(), cfg.long_value_threshold) {
                // Deduplicate across values by a digest so the set holds no second plaintext copy.
                if seen.insert(crate::crypto::sha256(&v)) {
                    patterns.push(v);
                    labels.push(label.clone());
                }
            }
        };
        let mut next_expiry = i64::MAX;
        if src.armed {
            for ((_, handle), values) in &src.vault {
                let label: Arc<str> = Arc::from(handle.as_str());
                for v in values {
                    add(&label, v, &mut patterns, &mut labels);
                }
            }
        }
        for s in &src.superseded {
            let label: Arc<str> = Arc::from(s.label.as_str());
            add(&label, &s.value, &mut patterns, &mut labels);
            next_expiry = next_expiry.min(s.expires_at_ms);
        }
        for e in src.ephemeral.values() {
            let label: Arc<str> = Arc::from(format!("ephemeral:{}", e.label));
            add(
                &label,
                e.value.expose().as_bytes(),
                &mut patterns,
                &mut labels,
            );
            next_expiry = next_expiry.min(e.expires_at_ms);
        }
        let longest = patterns.iter().map(|p| p.len()).max().unwrap_or(0);
        let ac = if patterns.is_empty() {
            None
        } else {
            match AhoCorasick::builder()
                .match_kind(MatchKind::LeftmostLongest)
                .build(patterns.iter().map(|p| p.as_slice()))
            {
                Ok(ac) => Some(ac),
                // The automaton exceeded aho-corasick's size limits (far beyond `max_patterns`). Keep the previous
                // set armed rather than swap in one that matches nothing.
                Err(_) => return,
            }
        };
        src.generation += 1;
        let count = labels.len();
        self.inner.set.store(Arc::new(ScrubSet {
            ac,
            labels,
            longest,
            generation: src.generation,
            next_expiry,
        }));
        self.inner.observer.on_event(&VaultEvent::ScrubberRebuilt {
            generation: src.generation,
            patterns: count,
            skipped,
        });
    }

    /// Number of global patterns the given extra values would add (for the `max_patterns` check of a commit).
    pub(crate) fn would_exceed(
        &self,
        replaced: Option<(ScopeId, &Handle)>,
        extra: &[Zeroizing<Vec<u8>>],
    ) -> bool {
        let cfg = &self.inner.cfg;
        let count = |v: &[u8]| {
            if v.len() < cfg.min_len() {
                0
            } else {
                variants::forms(v, cfg.min_len(), cfg.long_value_threshold).len()
            }
        };
        let src = self.src();
        let mut total: usize = 0;
        for ((s, h), values) in &src.vault {
            if replaced.is_some_and(|(rs, rh)| rs == *s && rh == h) {
                continue;
            }
            total += values.iter().map(|v| count(v)).sum::<usize>();
        }
        total += src
            .superseded
            .iter()
            .map(|s| count(&s.value))
            .sum::<usize>();
        total += src
            .ephemeral
            .values()
            .map(|e| count(e.value.expose().as_bytes()))
            .sum::<usize>();
        total += extra.iter().map(|v| count(v)).sum::<usize>();
        total > cfg.max_patterns
    }

    /// Replaces the vault's values, keeps values that changed or disappeared as superseded for
    /// `retain_superseded_ms`, arms the set and rebuilds it.
    pub(crate) fn set_vault_values(
        &self,
        values: BTreeMap<(ScopeId, Handle), Vec<Zeroizing<Vec<u8>>>>,
    ) {
        let now = self.now_ms();
        let retain = self.inner.cfg.retain_superseded_ms;
        let mut src = self.src();
        let old = std::mem::take(&mut src.vault);
        for ((scope, handle), old_values) in old {
            let new = values.get(&(scope, handle.clone()));
            for v in old_values {
                let still = new.is_some_and(|n| n.iter().any(|x| x.as_slice() == v.as_slice()));
                if !still && src.armed {
                    src.superseded.push(Superseded {
                        label: handle.as_str().to_owned(),
                        value: v,
                        expires_at_ms: now.saturating_add(retain),
                    });
                }
            }
        }
        src.vault = values;
        src.armed = true;
        self.rebuild_locked(&mut src);
    }

    /// Replaces the values of one handle (`None` removes them), keeping the old ones as superseded like
    /// [`Self::set_vault_values`]. Used when the full reload after a commit failed.
    pub(crate) fn set_vault_value(
        &self,
        key: (ScopeId, Handle),
        values: Option<Vec<Zeroizing<Vec<u8>>>>,
    ) {
        let now = self.now_ms();
        let retain = self.inner.cfg.retain_superseded_ms;
        let mut src = self.src();
        if let Some(old) = src.vault.remove(&key) {
            for v in old {
                let still = values
                    .as_ref()
                    .is_some_and(|n| n.iter().any(|x| x.as_slice() == v.as_slice()));
                if !still && src.armed {
                    src.superseded.push(Superseded {
                        label: key.1.as_str().to_owned(),
                        value: v,
                        expires_at_ms: now.saturating_add(retain),
                    });
                }
            }
        }
        if let Some(n) = values {
            src.vault.insert(key, n);
        }
        self.rebuild_locked(&mut src);
    }

    /// `SealMode::Full`: drops the vault's values and the superseded ones; ephemeral values stay (they belong to
    /// running host processes).
    pub(crate) fn clear_vault_values(&self) {
        let mut src = self.src();
        src.vault.clear();
        src.superseded.clear();
        src.armed = false;
        self.rebuild_locked(&mut src);
    }

    /// Adds a host-minted value to the global set. An invalid label is sanitised; a value shorter than the 8-byte
    /// minimum is not added (counted as skipped). `expires_at_ms = i64::MAX` means "until `remove_ephemeral`".
    pub fn register_ephemeral(
        &self,
        label: &str,
        value: SecretString,
        expires_at_ms: i64,
    ) -> EphemeralId {
        let label = if valid_label(label) {
            label.to_owned()
        } else {
            sanitize_label(label)
        };
        let mut src = self.src();
        let id = src.next_ephemeral;
        src.next_ephemeral += 1;
        src.ephemeral.insert(
            id,
            Ephemeral {
                label,
                value,
                expires_at_ms,
            },
        );
        self.rebuild_locked(&mut src);
        EphemeralId(id)
    }

    /// Drops an ephemeral value and rebuilds the set.
    pub fn remove_ephemeral(&self, id: EphemeralId) {
        let mut src = self.src();
        if src.ephemeral.remove(&id.0).is_some() {
            self.rebuild_locked(&mut src);
        }
    }

    /// One-shot scrub.
    pub fn scrub(&self, input: &[u8]) -> ScrubOutput {
        let set = self.current();
        let mut hits = Hits::default();
        let bytes = replace_all(&set, input, &mut hits);
        ScrubOutput {
            bytes,
            hits: hits.into_vec(),
        }
    }

    /// One-shot scrub of text (lossy only if an `Opaque` pattern splits a code point).
    pub fn scrub_str(&self, input: &str) -> (String, Vec<ScrubHit>) {
        let out = self.scrub(input.as_bytes());
        (String::from_utf8_lossy(&out.bytes).into_owned(), out.hits)
    }

    /// A new stream.
    pub fn stream(&self) -> ScrubStream {
        ScrubStream {
            scrubber: self.clone(),
            buf: Zeroizing::new(Vec::new()),
            hits: Hits::default(),
        }
    }

    /// A scoped pattern set private to one host session (spec 04 §12.7).
    ///
    /// # Errors
    ///
    /// `Limits(ScopedLabel)` for a label outside `^[a-z0-9][a-z0-9:._-]{0,95}$`.
    pub fn scoped(&self, label: &str) -> Result<ScopedScrubber, crate::error::TijoriError> {
        ScopedScrubber::new(self.clone(), label)
    }
}

/// Replaces every match in `input`.
fn replace_all(set: &ScrubSet, input: &[u8], hits: &mut Hits) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut pos = 0;
    for (start, end, label) in set.matches(input) {
        out.extend_from_slice(&input[pos..start]);
        marker(&mut out, label);
        hits.add(label);
        pos = end;
    }
    out.extend_from_slice(&input[pos..]);
    out
}

/// A stateful scrub stream (spec 04 §12.3): `concat(push outputs) ‖ finish()` equals `scrub(input)` for every
/// chunking, and at most `longest − 1` bytes are held back after each `push`.
pub struct ScrubStream {
    scrubber: Scrubber,
    buf: Zeroizing<Vec<u8>>,
    hits: Hits,
}

impl std::fmt::Debug for ScrubStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ScrubStream {{ held: {} }}", self.buf.len())
    }
}

impl ScrubStream {
    /// Adds a chunk; returns the bytes safe to emit now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let set = self.scrubber.current();
        self.buf.extend_from_slice(chunk);
        let hold = set.longest.saturating_sub(1);
        let e = self.buf.len().saturating_sub(hold);
        let mut out = Vec::with_capacity(e);
        let mut pos = 0;
        let mut cut = e;
        for (start, end, label) in set.matches(&self.buf) {
            if start >= e {
                break;
            }
            out.extend_from_slice(&self.buf[pos..start]);
            marker(&mut out, label);
            self.hits.add(label);
            pos = end;
            cut = cut.max(end);
        }
        out.extend_from_slice(&self.buf[pos..cut]);
        self.buf.drain(..cut);
        out
    }

    /// Flushes the holdback at end of stream.
    pub fn finish(mut self) -> (Vec<u8>, Vec<ScrubHit>) {
        let set = self.scrubber.current();
        let out = replace_all(&set, &self.buf, &mut self.hits);
        (out, std::mem::take(&mut self.hits).into_vec())
    }

    /// Bytes held back (≤ longest pattern − 1 after `push`).
    pub fn held(&self) -> usize {
        self.buf.len()
    }
}

#[cfg(test)]
impl ScrubStream {
    /// A copy of this stream's state.
    pub(crate) fn fork(&self) -> Self {
        ScrubStream {
            scrubber: self.scrubber.clone(),
            buf: Zeroizing::new(self.buf.to_vec()),
            hits: self.hits.clone(),
        }
    }

    /// Whether `other` is in the same state: the held bytes and hits, everything a later `push` or `finish`
    /// depends on besides the pattern set.
    pub(crate) fn same_state(&self, other: &Self) -> bool {
        self.buf.as_slice() == other.buf.as_slice() && self.hits.0 == other.hits.0
    }
}

#[cfg(test)]
mod tests;
