//! Scrubber tests (spec 04 Tests: `scrub_*`, `scoped_*`, `global_set_unaffected`, `leak_matcher_forms`).

mod split;

use std::collections::BTreeMap;
use std::sync::Arc;

use zeroize::Zeroizing;

use super::variants::forms;
use super::*;
use crate::encode::{self, B64};
use crate::error::{LimitWhat, TijoriError};
use crate::ids::{Handle, ScopeId};
use crate::secret::{SecretBytes, SecretString};
use crate::testkit::{FixedClock, RecordingObserver};

pub(super) const T0: i64 = 1_767_225_600_000;

pub(super) struct Fx {
    pub clock: Arc<FixedClock>,
    pub obs: Arc<RecordingObserver>,
    pub s: Scrubber,
}

pub(super) fn fx() -> Fx {
    fx_with(ScrubConfig::default())
}

pub(super) fn fx_with(cfg: ScrubConfig) -> Fx {
    let clock = Arc::new(FixedClock::new(T0));
    let obs = Arc::new(RecordingObserver::new());
    let s = Scrubber::new(clock.clone(), obs.clone(), cfg);
    Fx { clock, obs, s }
}

pub(super) fn h(name: &str) -> Handle {
    Handle::parse(&format!("vault://t/{name}")).unwrap()
}

pub(super) fn marker_of(name: &str) -> Vec<u8> {
    format!("[REDACTED:vault://t/{name}]").into_bytes()
}

impl Fx {
    /// Arms the global set with the given values (one handle per name, in scope DEFAULT).
    pub(super) fn arm(&self, list: &[(&str, &[u8])]) {
        let mut m: BTreeMap<(ScopeId, Handle), Vec<Zeroizing<Vec<u8>>>> = BTreeMap::new();
        for (name, v) in list {
            m.entry((ScopeId::DEFAULT, h(name)))
                .or_default()
                .push(Zeroizing::new(v.to_vec()));
        }
        self.s.set_vault_values(m);
    }

    /// (generation, patterns, skipped) of the last `ScrubberRebuilt` event.
    fn last_rebuilt(&self) -> (u64, usize, usize) {
        self.obs
            .events()
            .iter()
            .rev()
            .find_map(|e| match e {
                VaultEvent::ScrubberRebuilt {
                    generation,
                    patterns,
                    skipped,
                } => Some((*generation, *patterns, *skipped)),
                _ => None,
            })
            .unwrap()
    }

    fn rebuilds(&self) -> usize {
        self.obs
            .events()
            .iter()
            .filter(|e| matches!(e, VaultEvent::ScrubberRebuilt { .. }))
            .count()
    }
}

pub(super) fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// Deterministic xorshift filler.
pub(super) struct Rng(pub u64);

impl Rng {
    pub(super) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n as u64)).unwrap()
    }

    /// `n` bytes of lowercase text; no `/`, `"`, `\`, `%` or `+`, so encodings of it never change a neighbour.
    pub(super) fn text(&mut self, n: usize) -> Vec<u8> {
        const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789 .,;:-_";
        (0..n).map(|_| A[self.below(A.len())]).collect()
    }
}

/// Runs `input` through one stream in the given chunks; returns the output and the hits, and checks the holdback
/// bound after every push.
pub(super) fn stream_chunks(s: &Scrubber, chunks: &[&[u8]]) -> (Vec<u8>, Vec<ScrubHit>) {
    let bound = s.current().longest.saturating_sub(1);
    let mut st = s.stream();
    let mut out = Vec::new();
    for c in chunks {
        out.extend(st.push(c));
        assert!(st.held() <= bound, "held {} > {bound}", st.held());
    }
    let (tail, hits) = st.finish();
    out.extend(tail);
    (out, hits)
}

const SECRETS: [&[u8]; 4] = [
    b"s3cr3t-T0ken",
    br#"p>w?d~/"x1 y"#,
    b"tab\tnew\nline/x\\q",
    b"\xffopaque\x00bytes!",
];

#[test]
fn scrub_variants_detected() {
    let f = fx();
    let names: Vec<String> = (0..SECRETS.len()).map(|i| format!("s{i}")).collect();
    let list: Vec<(&str, &[u8])> = names
        .iter()
        .map(String::as_str)
        .zip(SECRETS.iter().copied())
        .collect();
    f.arm(&list);
    let mut rng = Rng(42);
    for (i, s) in SECRETS.iter().enumerate() {
        let m = marker_of(&names[i]);
        let fs = forms(s, 8, 1024);
        assert!(fs.len() >= 4, "{i}");
        for (form, v) in &fs {
            for off in 0..=5 {
                let mut hay = rng.text(off);
                hay.extend_from_slice(v);
                hay.extend(rng.text(7));
                let out = f.s.scrub(&hay);
                assert!(!contains(&out.bytes, v), "{i} {form:?} at {off}");
                assert!(contains(&out.bytes, &m), "{i} {form:?} at {off}");
            }
        }
        // The encodings of text around the secret, at every alignment, contain one of its patterns.
        for p in 0..=5 {
            for q in 0..=3 {
                let mut plain = rng.text(p);
                plain.extend_from_slice(s);
                plain.extend(rng.text(q));
                let encs = [
                    encode::base64(&plain, B64::Std, true),
                    encode::base64(&plain, B64::Url, false),
                    encode::percent(&plain, true, false),
                    encode::percent(&plain, false, false),
                    encode::percent(&plain, true, true),
                    encode::json_escape(&plain, false),
                    encode::json_escape(&plain, true),
                ];
                for (e, enc) in encs.iter().enumerate() {
                    let out = f.s.scrub(enc);
                    assert!(
                        out.hits
                            .iter()
                            .any(|h| h.label == format!("vault://t/s{i}")),
                        "secret {i} encoding {e} prefix {p} suffix {q}"
                    );
                }
            }
        }
    }
}

#[test]
fn scrub_one_shot_counts_hits_and_text() {
    let f = fx();
    f.arm(&[("a", b"alpha-secret-1"), ("b", b"bravo-secret-2")]);
    let out =
        f.s.scrub(b"x alpha-secret-1 y bravo-secret-2 alpha-secret-1");
    assert_eq!(
        out.bytes,
        b"x [REDACTED:vault://t/a] y [REDACTED:vault://t/b] [REDACTED:vault://t/a]".to_vec()
    );
    assert_eq!(
        out.hits,
        vec![
            ScrubHit {
                label: "vault://t/a".to_owned(),
                count: 2
            },
            ScrubHit {
                label: "vault://t/b".to_owned(),
                count: 1
            },
        ]
    );
    let (text, hits) = f.s.scrub_str("é alpha-secret-1");
    assert_eq!(text, "é [REDACTED:vault://t/a]");
    assert_eq!(hits.len(), 1);
    // An Opaque pattern that splits a code point makes the text lossy, never panics.
    f.arm(&[("o", b"\xa9-opaque-tail")]);
    let (text, _) = f.s.scrub_str("x\u{e9}-opaque-tail");
    assert!(text.contains("[REDACTED:vault://t/o]"));
    assert!(text.contains('\u{fffd}'));
    // Debug output carries no value.
    assert!(!format!("{:?}", f.s).contains("opaque"));
    let mut st = f.s.stream();
    let _ = st.push(b"\xa9-opaque");
    assert!(format!("{st:?}").contains("held"));
}

#[test]
fn scrub_unarmed_set_is_empty() {
    let f = fx();
    assert!(!f.s.armed());
    assert_eq!(f.s.generation(), 0);
    assert_eq!(f.s.pattern_count(), 0);
    let out = f.s.scrub(b"anything at all");
    assert_eq!(out.bytes, b"anything at all".to_vec());
    assert!(out.hits.is_empty());
    let (o, hits) = stream_chunks(&f.s, &[b"any", b"thing"]);
    assert_eq!(o, b"anything".to_vec());
    assert!(hits.is_empty());
    f.arm(&[]);
    assert!(f.s.armed());
    assert_eq!(f.s.generation(), 1);
}

#[test]
fn scrub_rotation_next_push() {
    let f = fx();
    f.arm(&[("a", b"old-secret-1")]);
    let mut st = f.s.stream();
    let mut out =
        st.push(b"emitted new-secret-2 then some filler text long enough to pass the holdback");
    assert!(contains(&out, b"new-secret-2"), "not in the set yet");
    let gen_before = f.s.generation();
    f.arm(&[("a", b"new-secret-2")]);
    assert!(f.s.generation() > gen_before);
    out.extend(st.push(b" again new-secret-2 and old-secret-1 end"));
    let (tail, hits) = st.finish();
    out.extend(tail);
    // Bytes already emitted are not rescanned; the next push uses the new set.
    assert_eq!(out.windows(12).filter(|w| *w == b"new-secret-2").count(), 1);
    let m = marker_of("a");
    assert_eq!(
        out.windows(m.len()).filter(|w| *w == m.as_slice()).count(),
        2
    );
    assert_eq!(hits[0].count, 2);
}

#[test]
fn scrub_superseded_retention_expires() {
    let f = fx_with(ScrubConfig {
        retain_superseded_ms: 1_000,
        ..ScrubConfig::default()
    });
    f.arm(&[("a", b"first-value-1"), ("b", b"stays-value-9")]);
    f.arm(&[("a", b"second-value-2"), ("b", b"stays-value-9")]);
    let both = f.s.scrub(b"first-value-1 second-value-2 stays-value-9");
    assert_eq!(both.hits[0].count, 2, "the superseded value is kept");
    // A deleted handle's value is superseded too.
    f.arm(&[("a", b"second-value-2")]);
    assert_eq!(f.s.scrub(b"stays-value-9").hits.len(), 1);
    f.clock.advance_ms(999);
    assert_eq!(f.s.scrub(b"first-value-1").hits.len(), 1);
    let g = f.s.generation();
    f.clock.advance_ms(1);
    let out = f.s.scrub(b"first-value-1 stays-value-9 second-value-2");
    assert!(contains(&out.bytes, b"first-value-1"));
    assert!(contains(&out.bytes, b"stays-value-9"));
    assert!(!contains(&out.bytes, b"second-value-2"));
    assert!(f.s.generation() > g, "expiry rebuilds the set");
}

#[test]
fn scrub_ephemeral_expiry() {
    let f = fx();
    let tok = "ephemeral-token-0123456789";
    let id = f.s.register_ephemeral("mcp:turn-1", tok.into(), T0 + 1_000);
    assert!(!f.s.armed(), "ephemeral values do not arm the vault set");
    let out = f.s.scrub_str(&format!("bearer {tok}")).0;
    assert_eq!(out, "bearer [REDACTED:ephemeral:mcp:turn-1]");
    f.clock.advance_ms(1_000);
    assert_eq!(f.s.scrub_str(tok).0, tok, "expired");
    // Removing an expired or unknown id is a no-op.
    let g = f.s.generation();
    f.s.remove_ephemeral(id);
    assert_eq!(f.s.generation(), g);
    // i64::MAX lasts until removed.
    let id = f.s.register_ephemeral("proxy:x", tok.into(), i64::MAX);
    f.clock.advance_ms(10_000_000_000);
    assert!(
        f.s.scrub_str(tok)
            .0
            .contains("[REDACTED:ephemeral:proxy:x]")
    );
    f.s.remove_ephemeral(id);
    assert_eq!(f.s.scrub_str(tok).0, tok);
    // Invalid labels are sanitised to the label grammar.
    let _ = f.s.register_ephemeral("Bad Label!", tok.into(), i64::MAX);
    assert!(
        f.s.scrub_str(tok)
            .0
            .contains("[REDACTED:ephemeral:bad_label_]")
    );
    let f = fx();
    let _ = f.s.register_ephemeral("-dash", tok.into(), i64::MAX);
    assert!(f.s.scrub_str(tok).0.contains("[REDACTED:ephemeral:x-dash]"));
    let f = fx();
    let _ =
        f.s.register_ephemeral(&"y".repeat(200), tok.into(), i64::MAX);
    let label = format!("[REDACTED:ephemeral:{}]", "y".repeat(96));
    assert!(f.s.scrub_str(tok).0.contains(&label));
}

#[test]
fn scrub_ephemeral_userinfo_url() {
    let f = fx();
    // 32 random bytes as base64url without padding: 43 characters.
    let raw: Vec<u8> = (0u8..32)
        .map(|i| i.wrapping_mul(37).wrapping_add(11))
        .collect();
    let tok = String::from_utf8(encode::base64(&raw, B64::Url, false).to_vec()).unwrap();
    assert_eq!(tok.len(), 43);
    let id =
        f.s.register_ephemeral("proxy:sbx1", SecretString::new(tok.clone()), i64::MAX);
    let marker = "[REDACTED:ephemeral:proxy:sbx1]";
    let url = format!("http://sbx1:{tok}@egress:3128");
    assert_eq!(
        f.s.scrub_str(&url).0,
        format!("http://sbx1:{marker}@egress:3128")
    );
    let env = format!("HTTP_PROXY={url}\nHTTPS_PROXY={url}\n");
    let bytes = env.as_bytes();
    for cut in [0, 17, 30, 50, bytes.len()] {
        let (o, hits) = stream_chunks(&f.s, &[&bytes[..cut], &bytes[cut..]]);
        let o = String::from_utf8(o).unwrap();
        assert!(!o.contains(&tok), "cut {cut}");
        assert_eq!(o.matches(marker).count(), 2);
        assert_eq!(hits[0].count, 2);
    }
    // remove_ephemeral stops redaction at the next push (the first token is pushed past the holdback first).
    let mut st = f.s.stream();
    let mut out = st.push(format!("{tok} {}", "-".repeat(80)).as_bytes());
    f.s.remove_ephemeral(id);
    out.extend(st.push(format!("{tok} ").as_bytes()));
    out.extend(st.finish().0);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(out.matches(marker).count(), 1);
    assert_eq!(out.matches(&tok).count(), 1);
    // An ephemeral value of 7 bytes is skipped and counted.
    let _ =
        f.s.register_ephemeral("proxy:short", "7-bytes".into(), i64::MAX);
    assert_eq!(f.last_rebuilt().2, 1);
    assert_eq!(f.s.scrub_str("x 7-bytes y").0, "x 7-bytes y");
}

#[test]
fn scrub_eof_flush() {
    let f = fx();
    f.arm(&[("a", b"secret-value-xyz")]);
    let mut st = f.s.stream();
    assert!(st.push(b"").is_empty());
    let out = st.push(b"data then secret-value-xyz");
    assert!(st.held() > 0);
    assert!(!contains(&out, b"secret"));
    let (tail, hits) = st.finish();
    let mut all = out;
    all.extend(tail);
    assert_eq!(all, b"data then [REDACTED:vault://t/a]".to_vec());
    assert_eq!(hits.len(), 1);
    // A partial match held back at EOF is flushed as plain text.
    let mut st = f.s.stream();
    let mut out = st.push(b"tail secret-val");
    out.extend(st.finish().0);
    assert_eq!(out, b"tail secret-val".to_vec());
}

#[test]
fn scrub_short_values_skipped() {
    let f = fx_with(ScrubConfig {
        min_len: 2, // never below 8
        ..ScrubConfig::default()
    });
    f.arm(&[("a", b"short77"), ("b", b"eight888")]);
    let (_, patterns, skipped) = f.last_rebuilt();
    assert_eq!(skipped, 1);
    assert!(patterns >= 2);
    assert_eq!(f.s.scrub(b"short77").bytes, b"short77".to_vec());
    assert_eq!(f.s.scrub(b"eight888").bytes, marker_of("b"));
    // Variants shorter than 8 bytes are dropped even for a value of 8 bytes or more.
    assert!(
        forms(b"eight888", 8, 1024)
            .iter()
            .all(|(_, v)| v.len() >= 8)
    );
}

#[test]
fn scrub_long_value_windows() {
    let f = fx();
    let mut rng = Rng(7);
    let v = rng.text(3_000);
    f.arm(&[("long", &v)]);
    assert_eq!(f.s.current().longest, 256);
    let out = f.s.scrub(&v);
    assert!(out.hits[0].count >= 10);
    // Any substring of 384 bytes or more contains a whole window at a 128-byte offset.
    for start in [0usize, 1, 100, 127, 128, 1000, 2_616] {
        let sub = &v[start..start + 384];
        assert!(!f.s.scrub(sub).hits.is_empty(), "start {start}");
    }
    // A short part of a long value is not a pattern (spec 04 §12.6).
    assert!(f.s.scrub(&v[5..200]).hits.is_empty());
    // A long value's base64 form is not a pattern either: only raw windows.
    assert!(
        f.s.scrub(&encode::base64(&v, B64::Std, true))
            .hits
            .is_empty()
    );
}

#[test]
fn scrub_max_patterns_checked() {
    let f = fx_with(ScrubConfig {
        max_patterns: 6,
        ..ScrubConfig::default()
    });
    f.arm(&[("a", b"plain-value-1")]);
    let one = forms(b"plain-value-1", 8, 1024).len();
    assert!(one <= 6);
    let extra = [Zeroizing::new(b"other-value-2".to_vec())];
    assert!(f.s.would_exceed(None, &extra));
    let a = h("a");
    assert!(!f.s.would_exceed(Some((ScopeId::DEFAULT, &a)), &extra));
    assert!(!f.s.would_exceed(None, &[Zeroizing::new(b"short".to_vec())]));
    let _ =
        f.s.register_ephemeral("e", "ephemeral-value-3".into(), i64::MAX);
    assert!(f.s.would_exceed(Some((ScopeId::DEFAULT, &a)), &extra));
    f.arm(&[("b", b"plain-value-9")]);
    assert!(f.s.would_exceed(None, &[]), "superseded values count");
}

#[test]
fn scrub_full_clear_keeps_ephemeral() {
    let f = fx();
    f.arm(&[("a", b"vault-value-1")]);
    f.arm(&[("a", b"vault-value-2")]);
    let _ =
        f.s.register_ephemeral("e", "ephemeral-value-3".into(), i64::MAX);
    f.s.clear_vault_values();
    assert!(!f.s.armed());
    let out = f.s.scrub(b"vault-value-1 vault-value-2 ephemeral-value-3");
    assert_eq!(
        out.bytes,
        b"vault-value-1 vault-value-2 [REDACTED:ephemeral:e]".to_vec()
    );
    // Re-arming after a full clear does not resurrect the old values as superseded.
    f.arm(&[("a", b"vault-value-4")]);
    assert!(f.s.scrub(b"vault-value-2").hits.is_empty());
}

#[test]
fn scrub_session_short_pattern_scoped() {
    let f = fx();
    f.arm(&[("a", b"global-secret-1")]);
    let sc = f.s.scoped("browser:s1").unwrap();
    assert_eq!(sc.label(), "browser:s1");
    sc.add(b"123456", T0 + 60_000).unwrap();
    sc.add(b"pw5ch", T0 + 60_000).unwrap();
    let input = b"code 123456 pass pw5ch and global-secret-1";
    let want = b"code [REDACTED:scoped:browser:s1] pass [REDACTED:scoped:browser:s1] and [REDACTED:vault://t/a]".to_vec();
    let out = sc.scrub(input);
    assert_eq!(out.bytes, want);
    assert_eq!(
        out.hits,
        vec![
            ScrubHit {
                label: "scoped:browser:s1".to_owned(),
                count: 2
            },
            ScrubHit {
                label: "vault://t/a".to_owned(),
                count: 1
            },
        ]
    );
    let (text, _) = sc.scrub_str("x 123456");
    assert_eq!(text, "x [REDACTED:scoped:browser:s1]");
    for cut in 0..=input.len() {
        let mut st = sc.stream();
        let mut o = st.push(&input[..cut]);
        o.extend(st.push(&input[cut..]));
        let (tail, hits) = st.finish();
        o.extend(tail);
        assert_eq!(o, want, "cut {cut}");
        assert_eq!(hits, out.hits);
    }
    assert!(format!("{sc:?}").contains("patterns: 2"));
    assert!(!format!("{:?}", sc.stream()).contains("123456"));
    // A value that is a vault secret and a scoped pattern is reported once, as the handle.
    sc.add(b"global-secret-1", T0 + 60_000).unwrap();
    let out = sc.scrub(b"global-secret-1");
    assert_eq!(out.bytes, marker_of("a"));
    assert_eq!(out.hits.len(), 1);
}

#[test]
fn global_set_unaffected() {
    let f = fx();
    f.arm(&[("a", b"global-secret-1")]);
    let generation = f.s.generation();
    let rebuilds = f.rebuilds();
    let patterns = f.s.pattern_count();
    let sc = f.s.scoped("browser:s1").unwrap();
    sc.add(b"123456", T0 + 60_000).unwrap();
    sc.add(b"pw5ch", T0 + 60_000).unwrap();
    assert_eq!(f.s.scrub(b"123456 pw5ch").bytes, b"123456 pw5ch".to_vec());
    let (o, _) = stream_chunks(&f.s, &[b"1234", b"56 pw5ch"]);
    assert_eq!(o, b"123456 pw5ch".to_vec());
    assert_eq!(f.s.generation(), generation);
    assert_eq!(f.rebuilds(), rebuilds);
    assert_eq!(f.s.pattern_count(), patterns);
    let other = f.s.scoped("browser:s2").unwrap();
    assert_eq!(other.scrub(b"123456 pw5ch").bytes, b"123456 pw5ch".to_vec());
    assert_eq!(f.s.config().min_len(), 8);
}

#[test]
fn scoped_bounds() {
    let f = fx_with(ScrubConfig {
        scoped_min_len: 1, // never below 4
        ..ScrubConfig::default()
    });
    let sc = f.s.scoped("browser:s1").unwrap();
    let len_err = Err(TijoriError::Limits(LimitWhat::ScopedPatternLength));
    assert_eq!(sc.add(b"abc", T0 + 1), len_err);
    assert!(sc.add(b"abcd", T0 + 1).is_ok());
    assert!(sc.add(&[b'x'; 1024], T0 + 1).is_ok());
    assert_eq!(sc.add(&[b'x'; 1025], T0 + 1), len_err);
    assert_eq!(
        sc.add(b"abcde", T0),
        Err(TijoriError::Limits(LimitWhat::ScopedPatternExpired))
    );
    for i in 2..64u32 {
        sc.add(format!("value-{i}").as_bytes(), T0 + 1).unwrap();
    }
    assert_eq!(sc.len(), 64);
    assert_eq!(
        sc.add(b"value-65", T0 + 1),
        Err(TijoriError::Limits(LimitWhat::ScopedPatterns))
    );
    for bad in ["", "Browser", "-x", "a b", &"x".repeat(97)] {
        assert_eq!(
            f.s.scoped(bad).unwrap_err(),
            TijoriError::Limits(LimitWhat::ScopedLabel),
            "{bad}"
        );
    }
    assert!(f.s.scoped(&"x".repeat(96)).is_ok());
    assert!(f.s.scoped("0:a.b_c-d").is_ok());
}

#[test]
fn scoped_raw_only() {
    let f = fx();
    let sc = f.s.scoped("browser:s1").unwrap();
    let v: &[u8] = br#"p>w?d~/"x1 y"#;
    sc.add(v, T0 + 60_000).unwrap();
    for (form, enc) in forms(v, 8, 1024) {
        let out = sc.scrub(&enc);
        if form == ScrubForm::Raw {
            assert_eq!(out.hits.len(), 1);
        } else {
            assert!(out.hits.is_empty(), "{form:?}");
            assert_eq!(out.bytes, enc.to_vec());
        }
    }
}

#[test]
fn scoped_expiry_remove_clear() {
    let f = fx();
    let sc = f.s.scoped("browser:s1").unwrap();
    let a = sc.add(b"aaaa1", T0 + 100).unwrap();
    let b = sc.add(b"bbbb2", T0 + 1_000).unwrap();
    let _c = sc.add(b"cccc3", T0 + 1_000).unwrap();
    assert_eq!(sc.len(), 3);
    assert!(!sc.is_empty());
    let clone = sc.clone();
    let d = clone.add(b"dddd4", T0 + 1_000).unwrap();
    assert_eq!(sc.len(), 4, "clones share the set");
    f.clock.advance_ms(100);
    assert_eq!(sc.len(), 3);
    assert_eq!(sc.scrub(b"aaaa1").bytes, b"aaaa1".to_vec());
    sc.remove(a); // expired: no-op
    sc.remove(b);
    assert_eq!(sc.len(), 2);
    assert_eq!(sc.scrub(b"bbbb2").bytes, b"bbbb2".to_vec());
    // remove and clear take effect at the next push.
    let mut st = sc.stream();
    let mut out = st.push(b"dddd4 ");
    clone.remove(d);
    out.extend(st.push(b"dddd4 cccc3 "));
    sc.clear();
    out.extend(st.push(b"cccc3"));
    out.extend(st.finish().0);
    assert_eq!(
        out,
        b"[REDACTED:scoped:browser:s1] dddd4 [REDACTED:scoped:browser:s1] cccc3".to_vec()
    );
    assert!(sc.is_empty());
    // A pattern added between pushes also covers bytes still held back.
    let sc = f.s.scoped("browser:s2").unwrap();
    sc.add(b"zzzzzzzz", T0 + 10_000).unwrap();
    let mut st = sc.stream();
    let mut out = st.push(b"xx abcd");
    assert!(st.held() > 0);
    sc.add(b"abcd", T0 + 10_000).unwrap();
    out.extend(st.push(b" tail"));
    out.extend(st.finish().0);
    assert_eq!(out, b"xx [REDACTED:scoped:browser:s2] tail".to_vec());
}

#[test]
fn leak_matcher_forms() {
    let v: &[u8] = br#"p>w?d~/"x1 y"#;
    let m = LeakMatcher::from_value(&SecretBytes::new(v.to_vec())).unwrap();
    let fs = forms(v, 8, 1024);
    assert_eq!(m.pattern_count(), fs.len());
    for (form, enc) in &fs {
        let mut hay = b"lead ".to_vec();
        hay.extend_from_slice(enc);
        hay.extend_from_slice(b" trail");
        let found = m.find(&hay);
        assert_eq!(found.len(), 1, "{form:?}");
        assert_eq!((found[0].start, found[0].end), (5, 5 + enc.len()));
        assert_eq!(found[0].form, *form);
    }
    // A 5-byte value gets the raw form only.
    let m = LeakMatcher::from_value(&SecretBytes::new(b"abc12".to_vec())).unwrap();
    assert_eq!(m.pattern_count(), 1);
    assert_eq!(m.find(b"x abc12 abc12").len(), 2);
    assert!(m.find(&encode::base64(b"abc12", B64::Std, true)).is_empty());
    assert_eq!(format!("{m:?}"), "LeakMatcher { patterns: 1 }");
    // Bounds.
    for bad in [3usize, 65_537] {
        assert_eq!(
            LeakMatcher::from_value(&SecretBytes::new(vec![b'a'; bad])).unwrap_err(),
            TijoriError::Limits(LimitWhat::LeakValueLength)
        );
    }
    let mut rng = Rng(3);
    let long = rng.text(65_536);
    let m = LeakMatcher::from_value(&SecretBytes::new(long.clone())).unwrap();
    assert!(m.pattern_count() > 500);
    assert!(!m.find(&long[1_000..1_500]).is_empty());
    // Values outside the bounds are skipped when built from a version's values.
    assert_eq!(
        LeakMatcher::from_values(&[b"abc", b"abcd"]).pattern_count(),
        1
    );
}

#[test]
fn scrub_streams_of_clones_share_the_set() {
    let f = fx();
    let other = f.s.clone();
    let mut st = other.stream();
    f.arm(&[("a", b"shared-secret-1")]);
    let mut out = st.push(b"shared-secret-1");
    out.extend(st.finish().0);
    assert_eq!(out, marker_of("a"));
    assert!(other.armed());
}
