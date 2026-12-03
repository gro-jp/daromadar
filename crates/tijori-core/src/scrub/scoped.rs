//! Scoped pattern sets (spec 04 §12.7): exact short values (4..=1024 bytes, raw form only) that one host session
//! knows are exposed to its own output for a while. Applied after the global pass, only by the set's own
//! `scrub`/`stream`; matched by tijori's own scan over zeroizing buffers, so dropping a pattern wipes the only copy
//! tijori made.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use zeroize::Zeroizing;

use super::variants::scan;
use super::{Hits, ScrubHit, ScrubOutput, ScrubStream, Scrubber, marker, valid_label};
use crate::error::{LimitWhat, TijoriError};

/// Id of a scoped pattern.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopedId(u64);

#[derive(Default)]
struct ScopedSet {
    patterns: BTreeMap<u64, (Zeroizing<Vec<u8>>, i64)>,
    next: u64,
}

/// A pattern set private to one host session. Clones share one list; the patterns are zeroized when removed,
/// expired, cleared or when the last clone drops.
#[derive(Clone)]
pub struct ScopedScrubber {
    base: Scrubber,
    label: String,
    marker_label: String,
    set: Arc<Mutex<ScopedSet>>,
}

impl std::fmt::Debug for ScopedScrubber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ScopedScrubber {{ label: {:?}, patterns: {} }}",
            self.label,
            self.len()
        )
    }
}

/// A snapshot of the live patterns, read once per `push`.
type Live = Vec<Zeroizing<Vec<u8>>>;

impl ScopedScrubber {
    pub(crate) fn new(base: Scrubber, label: &str) -> Result<Self, TijoriError> {
        if !valid_label(label) {
            return Err(TijoriError::Limits(LimitWhat::ScopedLabel));
        }
        Ok(ScopedScrubber {
            base,
            label: label.to_owned(),
            marker_label: format!("scoped:{label}"),
            set: Arc::new(Mutex::new(ScopedSet::default())),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ScopedSet> {
        self.set.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn prune(&self, s: &mut ScopedSet) {
        let now = self.base.now_ms();
        s.patterns.retain(|_, (_, exp)| *exp > now);
    }

    fn live(&self) -> Live {
        let mut s = self.lock();
        self.prune(&mut s);
        s.patterns
            .values()
            .map(|(v, _)| Zeroizing::new(v.to_vec()))
            .collect()
    }

    /// The set's label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Copies `value` into a zeroizing buffer.
    ///
    /// # Errors
    ///
    /// `Limits(ScopedPatternLength)` outside 4..=1024 bytes, `Limits(ScopedPatterns)` beyond 64 live patterns,
    /// `Limits(ScopedPatternExpired)` when `expires_at_ms` is not in the future.
    pub fn add(&self, value: &[u8], expires_at_ms: i64) -> Result<ScopedId, TijoriError> {
        let cfg = self.base.config();
        if value.len() < cfg.scoped_min_len() || value.len() > cfg.scoped_max_len {
            return Err(TijoriError::Limits(LimitWhat::ScopedPatternLength));
        }
        if expires_at_ms <= self.base.now_ms() {
            return Err(TijoriError::Limits(LimitWhat::ScopedPatternExpired));
        }
        let mut s = self.lock();
        self.prune(&mut s);
        if s.patterns.len() >= cfg.scoped_max_patterns {
            return Err(TijoriError::Limits(LimitWhat::ScopedPatterns));
        }
        let id = s.next;
        s.next += 1;
        s.patterns
            .insert(id, (Zeroizing::new(value.to_vec()), expires_at_ms));
        Ok(ScopedId(id))
    }

    /// Removes one pattern (unknown or expired ids are a no-op).
    pub fn remove(&self, id: ScopedId) {
        self.lock().patterns.remove(&id.0);
    }

    /// Removes every pattern.
    pub fn clear(&self) {
        self.lock().patterns.clear();
    }

    /// Live (unexpired) patterns.
    pub fn len(&self) -> usize {
        let mut s = self.lock();
        self.prune(&mut s);
        s.patterns.len()
    }

    /// Whether no live pattern remains.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn scoped_pass(&self, live: &Live, input: &[u8], hits: &mut Hits) -> Vec<u8> {
        let pats: Vec<&[u8]> = live.iter().map(|v| v.as_slice()).collect();
        let mut out = Vec::with_capacity(input.len());
        let mut pos = 0;
        for (start, end, _) in scan(input, &pats, input.len()) {
            out.extend_from_slice(&input[pos..start]);
            marker(&mut out, &self.marker_label);
            hits.add(&self.marker_label);
            pos = end;
        }
        out.extend_from_slice(&input[pos..]);
        out
    }

    /// The global pass, then the scoped pass over its output.
    pub fn scrub(&self, input: &[u8]) -> ScrubOutput {
        let global = self.base.scrub(input);
        let mut hits = Hits::default();
        hits.merge(global.hits);
        let live = self.live();
        let bytes = self.scoped_pass(&live, &global.bytes, &mut hits);
        ScrubOutput {
            bytes,
            hits: hits.into_vec(),
        }
    }

    /// As [`ScopedScrubber::scrub`] for text.
    pub fn scrub_str(&self, input: &str) -> (String, Vec<ScrubHit>) {
        let out = self.scrub(input.as_bytes());
        (String::from_utf8_lossy(&out.bytes).into_owned(), out.hits)
    }

    /// A stream: the global stream followed by a scoped stage with its own holdback.
    pub fn stream(&self) -> ScopedStream {
        ScopedStream {
            owner: self.clone(),
            global: self.base.stream(),
            buf: Zeroizing::new(Vec::new()),
            hits: Hits::default(),
        }
    }
}

/// The stream of a [`ScopedScrubber`].
pub struct ScopedStream {
    owner: ScopedScrubber,
    global: ScrubStream,
    buf: Zeroizing<Vec<u8>>,
    hits: Hits,
}

impl std::fmt::Debug for ScopedStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ScopedStream {{ held: {} }}", self.held())
    }
}

impl ScopedStream {
    /// Adds a chunk; returns the bytes safe to emit now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let g = self.global.push(chunk);
        let live = self.owner.live();
        self.buf.extend_from_slice(&g);
        let longest = live.iter().map(|v| v.len()).max().unwrap_or(0);
        let e = self.buf.len().saturating_sub(longest.saturating_sub(1));
        let pats: Vec<&[u8]> = live.iter().map(|v| v.as_slice()).collect();
        let mut out = Vec::with_capacity(e);
        let mut pos = 0;
        let mut cut = e;
        for (start, end, _) in scan(&self.buf, &pats, e) {
            out.extend_from_slice(&self.buf[pos..start]);
            marker(&mut out, &self.owner.marker_label);
            self.hits.add(&self.owner.marker_label);
            pos = end;
            cut = cut.max(end);
        }
        out.extend_from_slice(&self.buf[pos..cut]);
        self.buf.drain(..cut);
        out
    }

    /// Flushes both stages at end of stream.
    pub fn finish(mut self) -> (Vec<u8>, Vec<ScrubHit>) {
        let (g, ghits) = self.global.finish();
        self.buf.extend_from_slice(&g);
        let live = self.owner.live();
        let out = self.owner.scoped_pass(&live, &self.buf, &mut self.hits);
        self.hits.merge(ghits);
        (out, std::mem::take(&mut self.hits).into_vec())
    }

    /// Bytes held back by both stages.
    pub fn held(&self) -> usize {
        self.global.held() + self.buf.len()
    }
}
