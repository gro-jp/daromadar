//! Leak-scan matchers (spec 04 §12.8): the §12.2 forms of one value, matched by tijori's own scan over zeroizing
//! buffers, so the host can search stored data for a leaked value without holding the plaintext.

use zeroize::Zeroizing;

use super::variants::{ScrubForm, forms, scan};
use crate::error::{LimitWhat, TijoriError};
use crate::secret::SecretBytes;

/// One match.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LeakMatch {
    /// Start offset.
    pub start: usize,
    /// End offset (exclusive).
    pub end: usize,
    /// Which form matched.
    pub form: ScrubForm,
}

/// A short-lived matcher. No `Clone`; `Debug` prints the pattern count only; patterns are wiped on drop.
pub struct LeakMatcher {
    patterns: Vec<(ScrubForm, Zeroizing<Vec<u8>>)>,
}

impl std::fmt::Debug for LeakMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LeakMatcher {{ patterns: {} }}", self.patterns.len())
    }
}

impl LeakMatcher {
    /// From an owner-typed value: 4..=65,536 bytes. Values of 8 bytes or more get every §12.2 form of 8 bytes or
    /// more; shorter values the raw form only; values over 1,024 bytes the raw windows.
    ///
    /// # Errors
    ///
    /// `Limits(LeakValueLength)` outside 4..=65,536 bytes.
    pub fn from_value(value: &SecretBytes) -> Result<Self, TijoriError> {
        if !(4..=65_536).contains(&value.len()) {
            return Err(TijoriError::Limits(LimitWhat::LeakValueLength));
        }
        Ok(Self::from_values(&[value.expose()]))
    }

    /// From the scrub values of one secret version; values outside 4..=65,536 bytes are skipped.
    pub(crate) fn from_values(values: &[&[u8]]) -> Self {
        let mut patterns: Vec<(ScrubForm, Zeroizing<Vec<u8>>)> = Vec::new();
        for v in values {
            if !(4..=65_536).contains(&v.len()) {
                continue;
            }
            let fs = if v.len() >= 8 {
                forms(v, 8, 1024)
            } else {
                vec![(ScrubForm::Raw, Zeroizing::new(v.to_vec()))]
            };
            for (form, p) in fs {
                if !patterns.iter().any(|(_, q)| q.as_slice() == p.as_slice()) {
                    patterns.push((form, p));
                }
            }
        }
        LeakMatcher { patterns }
    }

    /// Matches in `haystack`, leftmost-longest, non-overlapping.
    pub fn find(&self, haystack: &[u8]) -> Vec<LeakMatch> {
        let pats: Vec<&[u8]> = self.patterns.iter().map(|(_, p)| p.as_slice()).collect();
        scan(haystack, &pats, haystack.len())
            .into_iter()
            .map(|(start, end, idx)| LeakMatch {
                start,
                end,
                form: self.patterns[idx].0,
            })
            .collect()
    }

    /// Number of patterns.
    pub fn pattern_count(&self) -> usize {
        self.patterns.len()
    }
}
