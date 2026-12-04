//! Spec 05 Tests "Terms" and "Interim enrollment" (this crate's half): the shipped digest is golden,
//! the encoding is §4.4's, and an acknowledgement counts only while its digest equals the shipped one.

use super::*;
use crate::contract::claude_profile;
use crate::hex;

/// The digest of the shipped claude quote set, version 1. A change of any quote changes it: bump
/// `quote_set_version` and update this value in the same change.
const CLAUDE_V1_DIGEST: &str = "c9b69386859b5f4ada2731a8929b8e8ae6ea7ffabca8329f1656a2288bce41ad";

#[test]
fn shipped_claude_digest_is_golden() {
    let set = quote_set(&ProviderId::claude()).expect("claude set");
    assert_eq!(
        (set.provider, set.quote_set_version, set.quotes.len()),
        ("claude", 1, 9)
    );
    assert_eq!(hex::encode(&set.digest()), CLAUDE_V1_DIGEST);
    assert_eq!(TERMS_QUOTE_SETS.len(), 1, "codex and agy arrive with M6");
    assert!(quote_set(&ProviderId::codex()).is_none());
}

#[test]
fn quotes_are_printed_with_their_urls() {
    let set = quote_set(&ProviderId::claude()).expect("claude set");
    for quote in set.quotes {
        assert!(quote.starts_with('"'), "{quote}");
        assert!(quote.contains("\" — https://"), "{quote}");
        assert!(!quote.contains("  ") && !quote.contains('\n'), "{quote}");
    }
    assert!(set.quotes[0].ends_with("(update October 7, 2026)"));
    assert!(set.text().contains("\n\n\"Update June 15, 2026:"));
    assert_eq!(set.text().matches("\n\n").count(), 8);
}

#[test]
fn encoding_follows_section_4_4() {
    let mut want = b"DRCN\x01".to_vec();
    want.push(0);
    want.extend(27u32.to_be_bytes());
    want.extend(b"daromadar.provider.terms.v1");
    want.push(1);
    want.extend(6u32.to_be_bytes());
    want.extend(b"claude");
    want.push(2);
    want.extend(4u32.to_be_bytes());
    want.extend(7u32.to_be_bytes());
    want.push(3);
    want.extend(15u32.to_be_bytes());
    want.extend(2u32.to_be_bytes());
    want.extend(1u32.to_be_bytes());
    want.extend(b"a");
    want.extend(2u32.to_be_bytes());
    want.extend(b"bc");
    assert_eq!(terms_encoding("claude", 7, &["a", "bc"]), want);
    assert_eq!(
        terms_digest("claude", 7, &["a", "bc"]),
        canon::sha256(&want)
    );
    // order matters, and the version is covered
    assert_ne!(
        terms_digest("claude", 7, &["bc", "a"]),
        terms_digest("claude", 7, &["a", "bc"])
    );
    assert_ne!(
        terms_digest("claude", 8, &["a", "bc"]),
        terms_digest("claude", 7, &["a", "bc"])
    );
}

#[test]
fn acknowledgement_counts_only_for_the_shipped_digest() {
    let set = quote_set(&ProviderId::claude()).expect("claude set");
    let mut row = claude_profile(1);
    assert!(!terms_acknowledged(&row), "never acknowledged");
    row.terms_ack_at_ms = Some(10);
    row.terms_digest = Some(set.digest());
    row.terms_quote_set_version = Some(1);
    assert!(terms_acknowledged(&row));
    // a bumped quote_set_version (the text changed in a release) makes the step run again
    let bumped = QuoteSet {
        quote_set_version: 2,
        ..*set
    };
    assert!(!bumped.acknowledged_by(&row));
    let changed = QuoteSet {
        quotes: &["\"other\" — https://example.com"],
        ..*set
    };
    assert!(!changed.acknowledged_by(&row));
    row.terms_digest = Some([0; 32]);
    assert!(!terms_acknowledged(&row));
    let mut codex = row.clone();
    codex.provider_id = ProviderId::codex();
    codex.terms_digest = Some(set.digest());
    assert!(!terms_acknowledged(&codex), "no codex set in this build");
}
