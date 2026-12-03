//! Scrub pattern forms of one value (spec 04 §12.2).

use zeroize::Zeroizing;

use crate::encode::{self, B64};

/// The form a pattern takes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ScrubForm {
    /// The value itself (or a 256-byte window of a long value).
    Raw,
    /// Standard base64 at byte alignment `k`.
    Base64Std {
        /// Alignment 0, 1 or 2.
        k: u8,
    },
    /// URL-safe base64 at byte alignment `k`.
    Base64Url {
        /// Alignment 0, 1 or 2.
        k: u8,
    },
    /// Percent-encoding (upper or lower hex).
    Percent,
    /// Percent-encoding with space as `+`.
    PercentForm,
    /// JSON string escaping.
    Json,
    /// JSON string escaping with `\/`.
    JsonSlash,
}

/// Window length for long values.
const WINDOW: usize = 256;
/// Window step for long values.
const STEP: usize = 128;

/// Every form of `s` of at least `min_len` bytes, deduplicated (first form wins). Values longer than
/// `long_threshold` contribute raw 256-byte windows at every 128-byte offset (plus one ending at the last byte)
/// instead.
pub(crate) fn forms(
    s: &[u8],
    min_len: usize,
    long_threshold: usize,
) -> Vec<(ScrubForm, Zeroizing<Vec<u8>>)> {
    let mut out: Vec<(ScrubForm, Zeroizing<Vec<u8>>)> = Vec::new();
    let mut push = |form: ScrubForm, v: Zeroizing<Vec<u8>>| {
        if v.len() >= min_len && !out.iter().any(|(_, o)| o.as_slice() == v.as_slice()) {
            out.push((form, v));
        }
    };
    if s.len() > long_threshold {
        let mut off = 0;
        while off + WINDOW <= s.len() {
            push(
                ScrubForm::Raw,
                Zeroizing::new(s[off..off + WINDOW].to_vec()),
            );
            off += STEP;
        }
        if s.len() >= WINDOW {
            push(
                ScrubForm::Raw,
                Zeroizing::new(s[s.len() - WINDOW..].to_vec()),
            );
        }
        return out;
    }
    push(ScrubForm::Raw, Zeroizing::new(s.to_vec()));
    for k in 0..3u8 {
        push(
            ScrubForm::Base64Std { k },
            encode::base64_aligned(s, usize::from(k), B64::Std),
        );
    }
    for k in 0..3u8 {
        push(
            ScrubForm::Base64Url { k },
            encode::base64_aligned(s, usize::from(k), B64::Url),
        );
    }
    push(ScrubForm::Percent, encode::percent(s, true, false));
    push(ScrubForm::Percent, encode::percent(s, false, false));
    if s.contains(&b' ') {
        push(ScrubForm::PercentForm, encode::percent(s, true, true));
        push(ScrubForm::PercentForm, encode::percent(s, false, true));
    }
    push(ScrubForm::Json, encode::json_escape(s, false));
    if s.contains(&b'/') {
        push(ScrubForm::JsonSlash, encode::json_escape(s, true));
    }
    out
}

/// Leftmost-longest, non-overlapping scan over a few patterns (scoped sets and leak matchers): at each position
/// the longest pattern that starts there wins, and the scan resumes after it. Returns (start, end, pattern index)
/// for matches starting before `start_limit`.
pub(crate) fn scan(
    hay: &[u8],
    patterns: &[&[u8]],
    start_limit: usize,
) -> Vec<(usize, usize, usize)> {
    // Positions whose byte starts no pattern are skipped without comparing.
    let mut first = [false; 256];
    for p in patterns {
        if let Some(&b) = p.first() {
            first[b as usize] = true;
        }
    }
    let end = hay.len().min(start_limit);
    let mut out = Vec::new();
    let mut i = 0;
    while i < end {
        if !first[hay[i] as usize] {
            i += 1;
            continue;
        }
        let mut best: Option<(usize, usize)> = None;
        for (idx, p) in patterns.iter().enumerate() {
            // Strictly longer than the best so far: empty patterns never match, ties keep the first.
            if p.len() > best.map_or(0, |(_, l)| l) && hay[i..].starts_with(p) {
                best = Some((idx, p.len()));
            }
        }
        match best {
            Some((idx, len)) => {
                out.push((i, i + len, idx));
                i += len;
            }
            None => i += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_of_examples() {
        let f = forms(b"s3cr3t-T0ken", 8, 1024);
        // raw, 3 base64 (std == url here), percent (upper == lower: nothing to escape), json == raw
        let names: Vec<ScrubForm> = f.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            names,
            vec![
                ScrubForm::Raw,
                ScrubForm::Base64Std { k: 0 },
                ScrubForm::Base64Std { k: 1 },
                ScrubForm::Base64Std { k: 2 },
            ]
        );
        let f = forms(br#"p>w?d~/"x1 y"#, 8, 1024);
        let kinds: Vec<ScrubForm> = f.iter().map(|(k, _)| *k).collect();
        for want in [
            ScrubForm::Base64Url { k: 0 },
            ScrubForm::Percent,
            ScrubForm::PercentForm,
            ScrubForm::Json,
            ScrubForm::JsonSlash,
        ] {
            assert!(kinds.contains(&want), "{want:?}");
        }
        // Short variants are dropped.
        assert!(
            forms(b"abcdefgh", 8, 1024)
                .iter()
                .all(|(_, v)| v.len() >= 8)
        );
        assert!(forms(b"abc", 8, 1024).is_empty());
        assert_eq!(forms(b"abcde", 4, 1024)[0].1.as_slice(), b"abcde");
    }

    #[test]
    fn long_values_use_windows() {
        let v: Vec<u8> = (0..1100u32)
            .map(|i| b"abcdefghijklmnopqrstuvwxyz"[(i % 26) as usize])
            .collect();
        let f = forms(&v, 8, 1024);
        assert!(
            f.iter()
                .all(|(k, p)| *k == ScrubForm::Raw && p.len() == WINDOW)
        );
        let mut v2 = v.clone();
        v2[0] = b'#';
        let f2 = forms(&v2, 8, 1024);
        assert!(f2.iter().any(|(_, p)| p.as_slice() == &v2[..WINDOW]));
        assert!(
            f2.iter()
                .any(|(_, p)| p.as_slice() == &v2[v2.len() - WINDOW..])
        );
    }

    #[test]
    fn scan_leftmost_longest() {
        let pats: [&[u8]; 3] = [b"ab", b"abc", b"bcd"];
        assert_eq!(scan(b"xabcd", &pats, 10), vec![(1, 4, 1)]);
        assert_eq!(scan(b"abab", &pats, 10), vec![(0, 2, 0), (2, 4, 0)]);
        assert_eq!(scan(b"xxabc", &pats, 2), vec![]);
        assert_eq!(scan(b"bcd", &[b"", b"bcd"], 10), vec![(0, 3, 1)]);
    }
}
