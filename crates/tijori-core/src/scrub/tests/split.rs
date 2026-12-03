//! The stream property (spec 04 §12.3, §12.7): for every input and every chunking, the stream output equals the
//! one-shot scrub, and the holdback stays within its bound after every push. `scrub_split_exhaustive` and
//! `scoped_split_exhaustive` run a corpus of 40 inputs (≤ 96 bytes) through every pair of split points (which
//! includes every single split point); they are split into tests of a few inputs each to stay within the fast
//! tier's per-test budget. A bounded proptest adds random secrets, encodings and chunkings; the slow tier runs it
//! with 2,048 cases and up to 1,000 patterns.

use proptest::prelude::*;

use super::super::variants::forms;
use super::super::{ScopedScrubber, ScopedStream, ScrubStream, Scrubber};
use super::{Fx, Rng, T0, fx, stream_chunks};

/// Vault secrets of the corpus: overlapping (`A`/`B`), special characters (`C`), a space and a slash (`D`).
const A: &[u8] = b"abcdefgh12";
const B: &[u8] = b"defgh12345";
const C: &[u8] = br#"p>w?d~/"x1"#;
const D: &[u8] = b"key with space/1";
/// Scoped values of 4–7 bytes, one inside `A`.
const SCOPED: [&[u8]; 4] = [b"1234", b"pw5ch", b"abc12z", b"gh12"];

fn armed() -> Fx {
    let f = fx();
    f.arm(&[("a", A), ("b", B), ("c", C), ("d", D)]);
    f
}

fn scoped(f: &Fx) -> ScopedScrubber {
    let sc = f.s.scoped("browser:s1").unwrap();
    for v in SCOPED {
        sc.add(v, T0 + 60_000).unwrap();
    }
    sc
}

/// Building blocks: every form of every secret, adjacent and overlapping secrets, near misses and scoped values.
fn pieces() -> Vec<Vec<u8>> {
    let mut p: Vec<Vec<u8>> = Vec::new();
    for s in [A, B, C, D] {
        for (_, v) in forms(s, 8, 1024) {
            p.push(v.to_vec());
        }
        let mut miss = s.to_vec();
        *miss.last_mut().unwrap() ^= 1;
        p.push(miss);
        p.push(s[1..].to_vec());
        p.push(s[..s.len() - 1].to_vec());
    }
    p.push(b"abcdefgh12345".to_vec()); // A and B overlapping
    p.push([A, A].concat()); // adjacent
    p.push([A, B].concat());
    p.push([C, D].concat());
    for v in SCOPED {
        p.push(v.to_vec());
        p.push([v, A].concat());
    }
    p
}

/// 40 inputs of at most 96 bytes: a few written out, the rest drawn from the pieces with filler between them.
fn corpus() -> Vec<Vec<u8>> {
    let mut c: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        A.to_vec(),
        b"abcdefgh12345 defgh12345abcdefgh12".to_vec(),
        [b"x".as_slice(), C, D, b"y"].concat(),
        b"near abcdefgh13 defgh1234 bcdefgh12 1234 pw5ch".to_vec(),
    ];
    let p = pieces();
    let mut rng = Rng(0x5eed);
    while c.len() < 40 {
        let mut input = Vec::new();
        for _ in 0..2 + rng.below(4) {
            let filler = rng.below(5);
            input.extend(rng.text(filler));
            input.extend_from_slice(&p[rng.below(p.len())]);
        }
        // Most inputs are kept to 64 bytes so that the fast tier stays quick; every eighth uses the full 96.
        input.truncate(if c.len().is_multiple_of(8) { 96 } else { 64 });
        c.push(input);
    }
    c
}

/// The chunking property for one input, over every pair of split points and beyond (spec 04 §12.3).
///
/// `S_i` is the state (emitted bytes, held bytes, hits) after one `push` of `input[..i]` into a fresh stream. For
/// every `k <= i` the test pushes `input[k..i]` into a copy of `S_k` and requires the result to equal `S_i`. A
/// stream's next step depends only on its state, so by induction over the chunks every chunking of `input`
/// (every single and every pair of split points included) ends in `S_n`, whose `finish` must equal the one-shot
/// scrub; every single split is also run to the end. This needs one `push` per pair `k <= i` instead of three,
/// which keeps the 40-input corpus inside the fast tier.
fn check_global(s: &Scrubber, input: &[u8], ks: std::ops::Range<usize>) {
    let n = input.len();
    let want = s.scrub(input);
    let bound = s.current().longest.saturating_sub(1);
    let states: Vec<(Vec<u8>, ScrubStream)> = (0..=n)
        .map(|i| {
            let mut st = s.stream();
            let out = st.push(&input[..i]);
            assert!(st.held() <= bound);
            (out, st)
        })
        .collect();
    for k in ks.start..ks.end.min(n + 1) {
        let (prefix, sk) = &states[k];
        for i in k..=n {
            let mut st = sk.fork();
            let out = st.push(&input[k..i]);
            assert!(st.held() <= bound, "held {} > {bound}", st.held());
            let want_out = &states[i].0;
            assert_eq!(
                prefix.len() + out.len(),
                want_out.len(),
                "split {k} {i} of {input:?}"
            );
            assert!(
                want_out.starts_with(prefix) && want_out.ends_with(&out),
                "split {k} {i}"
            );
            assert!(st.same_state(&states[i].1), "split {k} {i}");
        }
        let mut st = sk.fork();
        let mut out = prefix.clone();
        out.extend(st.push(&input[k..]));
        let (tail, hits) = st.finish();
        out.extend(tail);
        assert_eq!(out, want.bytes, "split {k} of {input:?}");
        assert_eq!(hits, want.hits, "split {k}");
    }
}

/// As [`check_global`] for a scoped stream (spec 04 §12.7: the property holds for the composition).
fn check_scoped(sc: &ScopedScrubber, bound: usize, input: &[u8], ks: std::ops::Range<usize>) {
    let n = input.len();
    let want = sc.scrub(input);
    let states: Vec<(Vec<u8>, ScopedStream)> = (0..=n)
        .map(|i| {
            let mut st = sc.stream();
            let out = st.push(&input[..i]);
            assert!(st.held() <= bound);
            (out, st)
        })
        .collect();
    for k in ks.start..ks.end.min(n + 1) {
        let (prefix, sk) = &states[k];
        for i in k..=n {
            let mut st = sk.fork();
            let out = st.push(&input[k..i]);
            assert!(st.held() <= bound, "held {} > {bound}", st.held());
            let want_out = &states[i].0;
            assert_eq!(
                prefix.len() + out.len(),
                want_out.len(),
                "split {k} {i} of {input:?}"
            );
            assert!(
                want_out.starts_with(prefix) && want_out.ends_with(&out),
                "split {k} {i}"
            );
            assert!(st.same_state(&states[i].1), "split {k} {i}");
        }
        let mut st = sk.fork();
        let mut out = prefix.clone();
        out.extend(st.push(&input[k..]));
        let (tail, hits) = st.finish();
        out.extend(tail);
        assert_eq!(out, want.bytes, "split {k} of {input:?}");
        assert_eq!(hits, want.hits, "split {k}");
    }
}

/// The split points `k` of part `part` (0 or 1) of an input of length `n`: the two parts check about the same
/// number of pairs `k <= i`.
fn k_part(n: usize, part: usize) -> std::ops::Range<usize> {
    let total: usize = (0..=n).map(|k| n - k + 1).sum();
    let mut acc = 0;
    let mut mid = 0;
    while mid <= n && 2 * acc < total {
        acc += n - mid + 1;
        mid += 1;
    }
    if part == 0 { 0..mid } else { mid..n + 1 }
}

fn global_case(index: usize) {
    let f = armed();
    let input = &corpus()[index];
    check_global(&f.s, input, 0..input.len() + 1);
}

fn scoped_case(index: usize, part: usize) {
    let f = armed();
    let sc = scoped(&f);
    let longest_scoped = SCOPED.iter().map(|v| v.len()).max().unwrap();
    let bound = (f.s.current().longest - 1) + (longest_scoped - 1);
    let input = &corpus()[index];
    check_scoped(&sc, bound, input, k_part(input.len(), part));
}

#[test]
fn corpus_shape() {
    let c = corpus();
    assert_eq!(c.len(), 40);
    assert!(c.iter().all(|i| i.len() <= 96));
    // The corpus exercises every form of every secret and the scoped values.
    let f = armed();
    let sc = scoped(&f);
    let all = c.concat();
    let hits = sc.scrub(&all).hits;
    for label in [
        "vault://t/a",
        "vault://t/b",
        "vault://t/c",
        "vault://t/d",
        "scoped:browser:s1",
    ] {
        assert!(hits.iter().any(|h| h.label == label), "{label}");
    }
}

// One test per input (and, for the scoped stream, per half of its split points) keeps each test within the
// fast tier's per-test budget.
#[test]
fn scrub_split_exhaustive_00() {
    global_case(0);
}

#[test]
fn scrub_split_exhaustive_01() {
    global_case(1);
}

#[test]
fn scrub_split_exhaustive_02() {
    global_case(2);
}

#[test]
fn scrub_split_exhaustive_03() {
    global_case(3);
}

#[test]
fn scrub_split_exhaustive_04() {
    global_case(4);
}

#[test]
fn scrub_split_exhaustive_05() {
    global_case(5);
}

#[test]
fn scrub_split_exhaustive_06() {
    global_case(6);
}

#[test]
fn scrub_split_exhaustive_07() {
    global_case(7);
}

#[test]
fn scrub_split_exhaustive_08() {
    global_case(8);
}

#[test]
fn scrub_split_exhaustive_09() {
    global_case(9);
}

#[test]
fn scrub_split_exhaustive_10() {
    global_case(10);
}

#[test]
fn scrub_split_exhaustive_11() {
    global_case(11);
}

#[test]
fn scrub_split_exhaustive_12() {
    global_case(12);
}

#[test]
fn scrub_split_exhaustive_13() {
    global_case(13);
}

#[test]
fn scrub_split_exhaustive_14() {
    global_case(14);
}

#[test]
fn scrub_split_exhaustive_15() {
    global_case(15);
}

#[test]
fn scrub_split_exhaustive_16() {
    global_case(16);
}

#[test]
fn scrub_split_exhaustive_17() {
    global_case(17);
}

#[test]
fn scrub_split_exhaustive_18() {
    global_case(18);
}

#[test]
fn scrub_split_exhaustive_19() {
    global_case(19);
}

#[test]
fn scrub_split_exhaustive_20() {
    global_case(20);
}

#[test]
fn scrub_split_exhaustive_21() {
    global_case(21);
}

#[test]
fn scrub_split_exhaustive_22() {
    global_case(22);
}

#[test]
fn scrub_split_exhaustive_23() {
    global_case(23);
}

#[test]
fn scrub_split_exhaustive_24() {
    global_case(24);
}

#[test]
fn scrub_split_exhaustive_25() {
    global_case(25);
}

#[test]
fn scrub_split_exhaustive_26() {
    global_case(26);
}

#[test]
fn scrub_split_exhaustive_27() {
    global_case(27);
}

#[test]
fn scrub_split_exhaustive_28() {
    global_case(28);
}

#[test]
fn scrub_split_exhaustive_29() {
    global_case(29);
}

#[test]
fn scrub_split_exhaustive_30() {
    global_case(30);
}

#[test]
fn scrub_split_exhaustive_31() {
    global_case(31);
}

#[test]
fn scrub_split_exhaustive_32() {
    global_case(32);
}

#[test]
fn scrub_split_exhaustive_33() {
    global_case(33);
}

#[test]
fn scrub_split_exhaustive_34() {
    global_case(34);
}

#[test]
fn scrub_split_exhaustive_35() {
    global_case(35);
}

#[test]
fn scrub_split_exhaustive_36() {
    global_case(36);
}

#[test]
fn scrub_split_exhaustive_37() {
    global_case(37);
}

#[test]
fn scrub_split_exhaustive_38() {
    global_case(38);
}

#[test]
fn scrub_split_exhaustive_39() {
    global_case(39);
}

#[test]
fn scoped_split_exhaustive_00a() {
    scoped_case(0, 0);
}

#[test]
fn scoped_split_exhaustive_00b() {
    scoped_case(0, 1);
}

#[test]
fn scoped_split_exhaustive_01a() {
    scoped_case(1, 0);
}

#[test]
fn scoped_split_exhaustive_01b() {
    scoped_case(1, 1);
}

#[test]
fn scoped_split_exhaustive_02a() {
    scoped_case(2, 0);
}

#[test]
fn scoped_split_exhaustive_02b() {
    scoped_case(2, 1);
}

#[test]
fn scoped_split_exhaustive_03a() {
    scoped_case(3, 0);
}

#[test]
fn scoped_split_exhaustive_03b() {
    scoped_case(3, 1);
}

#[test]
fn scoped_split_exhaustive_04a() {
    scoped_case(4, 0);
}

#[test]
fn scoped_split_exhaustive_04b() {
    scoped_case(4, 1);
}

#[test]
fn scoped_split_exhaustive_05a() {
    scoped_case(5, 0);
}

#[test]
fn scoped_split_exhaustive_05b() {
    scoped_case(5, 1);
}

#[test]
fn scoped_split_exhaustive_06a() {
    scoped_case(6, 0);
}

#[test]
fn scoped_split_exhaustive_06b() {
    scoped_case(6, 1);
}

#[test]
fn scoped_split_exhaustive_07a() {
    scoped_case(7, 0);
}

#[test]
fn scoped_split_exhaustive_07b() {
    scoped_case(7, 1);
}

#[test]
fn scoped_split_exhaustive_08a() {
    scoped_case(8, 0);
}

#[test]
fn scoped_split_exhaustive_08b() {
    scoped_case(8, 1);
}

#[test]
fn scoped_split_exhaustive_09a() {
    scoped_case(9, 0);
}

#[test]
fn scoped_split_exhaustive_09b() {
    scoped_case(9, 1);
}

#[test]
fn scoped_split_exhaustive_10a() {
    scoped_case(10, 0);
}

#[test]
fn scoped_split_exhaustive_10b() {
    scoped_case(10, 1);
}

#[test]
fn scoped_split_exhaustive_11a() {
    scoped_case(11, 0);
}

#[test]
fn scoped_split_exhaustive_11b() {
    scoped_case(11, 1);
}

#[test]
fn scoped_split_exhaustive_12a() {
    scoped_case(12, 0);
}

#[test]
fn scoped_split_exhaustive_12b() {
    scoped_case(12, 1);
}

#[test]
fn scoped_split_exhaustive_13a() {
    scoped_case(13, 0);
}

#[test]
fn scoped_split_exhaustive_13b() {
    scoped_case(13, 1);
}

#[test]
fn scoped_split_exhaustive_14a() {
    scoped_case(14, 0);
}

#[test]
fn scoped_split_exhaustive_14b() {
    scoped_case(14, 1);
}

#[test]
fn scoped_split_exhaustive_15a() {
    scoped_case(15, 0);
}

#[test]
fn scoped_split_exhaustive_15b() {
    scoped_case(15, 1);
}

#[test]
fn scoped_split_exhaustive_16a() {
    scoped_case(16, 0);
}

#[test]
fn scoped_split_exhaustive_16b() {
    scoped_case(16, 1);
}

#[test]
fn scoped_split_exhaustive_17a() {
    scoped_case(17, 0);
}

#[test]
fn scoped_split_exhaustive_17b() {
    scoped_case(17, 1);
}

#[test]
fn scoped_split_exhaustive_18a() {
    scoped_case(18, 0);
}

#[test]
fn scoped_split_exhaustive_18b() {
    scoped_case(18, 1);
}

#[test]
fn scoped_split_exhaustive_19a() {
    scoped_case(19, 0);
}

#[test]
fn scoped_split_exhaustive_19b() {
    scoped_case(19, 1);
}

#[test]
fn scoped_split_exhaustive_20a() {
    scoped_case(20, 0);
}

#[test]
fn scoped_split_exhaustive_20b() {
    scoped_case(20, 1);
}

#[test]
fn scoped_split_exhaustive_21a() {
    scoped_case(21, 0);
}

#[test]
fn scoped_split_exhaustive_21b() {
    scoped_case(21, 1);
}

#[test]
fn scoped_split_exhaustive_22a() {
    scoped_case(22, 0);
}

#[test]
fn scoped_split_exhaustive_22b() {
    scoped_case(22, 1);
}

#[test]
fn scoped_split_exhaustive_23a() {
    scoped_case(23, 0);
}

#[test]
fn scoped_split_exhaustive_23b() {
    scoped_case(23, 1);
}

#[test]
fn scoped_split_exhaustive_24a() {
    scoped_case(24, 0);
}

#[test]
fn scoped_split_exhaustive_24b() {
    scoped_case(24, 1);
}

#[test]
fn scoped_split_exhaustive_25a() {
    scoped_case(25, 0);
}

#[test]
fn scoped_split_exhaustive_25b() {
    scoped_case(25, 1);
}

#[test]
fn scoped_split_exhaustive_26a() {
    scoped_case(26, 0);
}

#[test]
fn scoped_split_exhaustive_26b() {
    scoped_case(26, 1);
}

#[test]
fn scoped_split_exhaustive_27a() {
    scoped_case(27, 0);
}

#[test]
fn scoped_split_exhaustive_27b() {
    scoped_case(27, 1);
}

#[test]
fn scoped_split_exhaustive_28a() {
    scoped_case(28, 0);
}

#[test]
fn scoped_split_exhaustive_28b() {
    scoped_case(28, 1);
}

#[test]
fn scoped_split_exhaustive_29a() {
    scoped_case(29, 0);
}

#[test]
fn scoped_split_exhaustive_29b() {
    scoped_case(29, 1);
}

#[test]
fn scoped_split_exhaustive_30a() {
    scoped_case(30, 0);
}

#[test]
fn scoped_split_exhaustive_30b() {
    scoped_case(30, 1);
}

#[test]
fn scoped_split_exhaustive_31a() {
    scoped_case(31, 0);
}

#[test]
fn scoped_split_exhaustive_31b() {
    scoped_case(31, 1);
}

#[test]
fn scoped_split_exhaustive_32a() {
    scoped_case(32, 0);
}

#[test]
fn scoped_split_exhaustive_32b() {
    scoped_case(32, 1);
}

#[test]
fn scoped_split_exhaustive_33a() {
    scoped_case(33, 0);
}

#[test]
fn scoped_split_exhaustive_33b() {
    scoped_case(33, 1);
}

#[test]
fn scoped_split_exhaustive_34a() {
    scoped_case(34, 0);
}

#[test]
fn scoped_split_exhaustive_34b() {
    scoped_case(34, 1);
}

#[test]
fn scoped_split_exhaustive_35a() {
    scoped_case(35, 0);
}

#[test]
fn scoped_split_exhaustive_35b() {
    scoped_case(35, 1);
}

#[test]
fn scoped_split_exhaustive_36a() {
    scoped_case(36, 0);
}

#[test]
fn scoped_split_exhaustive_36b() {
    scoped_case(36, 1);
}

#[test]
fn scoped_split_exhaustive_37a() {
    scoped_case(37, 0);
}

#[test]
fn scoped_split_exhaustive_37b() {
    scoped_case(37, 1);
}

#[test]
fn scoped_split_exhaustive_38a() {
    scoped_case(38, 0);
}

#[test]
fn scoped_split_exhaustive_38b() {
    scoped_case(38, 1);
}

#[test]
fn scoped_split_exhaustive_39a() {
    scoped_case(39, 0);
}

#[test]
fn scoped_split_exhaustive_39b() {
    scoped_case(39, 1);
}

/// Random secrets embedded in random bytes, each in a random form, then cut at random points.
fn prop_case(
    secrets: &[Vec<u8>],
    layout: &[(usize, usize, Vec<u8>)],
    cuts: &[usize],
) -> Result<(), TestCaseError> {
    let f = fx();
    let names: Vec<String> = (0..secrets.len()).map(|i| format!("p{i}")).collect();
    let list: Vec<(&str, &[u8])> = names
        .iter()
        .map(String::as_str)
        .zip(secrets.iter().map(Vec::as_slice))
        .collect();
    f.arm(&list);
    let mut input = Vec::new();
    for (si, fi, filler) in layout {
        let fs = forms(&secrets[si % secrets.len()], 8, 1024);
        input.extend_from_slice(filler);
        input.extend_from_slice(&fs[fi % fs.len()].1);
    }
    let mut points: Vec<usize> = cuts.iter().map(|c| c % (input.len() + 1)).collect();
    points.sort_unstable();
    let mut chunks: Vec<&[u8]> = Vec::new();
    let mut prev = 0;
    for p in points {
        chunks.push(&input[prev..p]);
        prev = p;
    }
    chunks.push(&input[prev..]);
    let want = f.s.scrub(&input);
    let (out, hits) = stream_chunks(&f.s, &chunks);
    prop_assert_eq!(&out, &want.bytes);
    prop_assert_eq!(&hits, &want.hits);
    prop_assert!(!want.hits.is_empty(), "an embedded form is always found");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    #[test]
    fn scrub_stream_equals_one_shot_prop(
        secrets in prop::collection::vec(prop::collection::vec(any::<u8>(), 8..20), 1..3),
        layout in prop::collection::vec((0usize..3, 0usize..12, prop::collection::vec(any::<u8>(), 0..5)), 1..5),
        cuts in prop::collection::vec(0usize..300, 0..6),
    ) {
        prop_case(&secrets, &layout, &cuts)?;
    }
}

mod slow {
    use proptest::prelude::*;

    use super::prop_case;
    use crate::inject::Clock;
    use crate::scrub::tests::{Rng, fx};

    proptest! {
        // Spec 11 §3.5: ≥ 2,048 cases; spec 04 Tests: up to 1,000 patterns.
        #![proptest_config(ProptestConfig { cases: 2_048, ..ProptestConfig::default() })]

        #[test]
        fn scrub_stream_equals_one_shot_many_patterns(
            secrets in prop::collection::vec(prop::collection::vec(any::<u8>(), 8..40), 1..120),
            layout in prop::collection::vec((0usize..120, 0usize..12, prop::collection::vec(any::<u8>(), 0..40)), 1..40),
            cuts in prop::collection::vec(0usize..4_000, 0..40),
        ) {
            prop_case(&secrets, &layout, &cuts)?;
        }
    }

    /// Benchmark target (spec 04 §12.4): build the set for 10,000 secrets on the dev machine. Recorded, not gated.
    #[test]
    fn scrub_set_build_10k_secrets() {
        let f = fx();
        let mut rng = Rng(11);
        let values: Vec<(String, Vec<u8>)> = (0..10_000)
            .map(|i| (format!("k{i}"), rng.text(24)))
            .collect();
        let list: Vec<(&str, &[u8])> = values
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_slice()))
            .collect();
        let clock = crate::system::SystemClock;
        let start = clock.now_ms();
        f.arm(&list);
        let took = clock.now_ms() - start;
        println!(
            "scrub set build: 10,000 secrets, {} patterns, {took} ms",
            f.s.pattern_count()
        );
        assert!(f.s.pattern_count() >= 10_000);
        assert!(!f.s.scrub(&values[9_999].1).hits.is_empty());
    }
}
