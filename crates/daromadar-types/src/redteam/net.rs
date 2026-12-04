//! SEC-NET-12 (spec 14 §10, INV-15): a per-turn MCP bearer is minted from the injected `Entropy`,
//! 32 bytes, and from nothing else (`McpToken::generate`, spec 00 §15.2, spec 16 §4.1).

use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::Entropy;
use crate::canon;
use crate::dispatch::{McpToken, TokenHash, hash_presented};

/// Serves scripted bytes and records every request.
struct Scripted {
    next: Mutex<u8>,
    requests: Mutex<Vec<usize>>,
}

impl Entropy for Scripted {
    fn fill(&self, buf: &mut [u8]) {
        self.requests.lock().unwrap().push(buf.len());
        let mut next = self.next.lock().unwrap();
        for b in buf.iter_mut() {
            *b = *next;
            *next = next.wrapping_add(1);
        }
    }
}

#[test]
fn sec_net_12_token_minted_from_injected_entropy_32_bytes() {
    let entropy = Scripted {
        next: Mutex::new(0x40),
        requests: Mutex::new(Vec::new()),
    };
    let (first, first_hash) = McpToken::generate(&entropy);
    let (second, second_hash) = McpToken::generate(&entropy);
    assert_eq!(
        *entropy.requests.lock().unwrap(),
        [32, 32],
        "each token draws exactly one 32-byte fill from the injected source"
    );
    let first_raw: Vec<u8> = (0x40..0x60).collect();
    let second_raw: Vec<u8> = (0x60..0x80).collect();
    for (token, hash, raw) in [
        (&first, first_hash, &first_raw),
        (&second, second_hash, &second_raw),
    ] {
        let text = token.expose();
        assert_eq!(text.len(), McpToken::LEN);
        let body = URL_SAFE_NO_PAD
            .decode(&text[McpToken::PREFIX.len()..])
            .unwrap();
        assert_eq!(
            &body, raw,
            "the token is the injected bytes and nothing else"
        );
        assert_eq!(hash, TokenHash(canon::sha256(raw)));
        assert_eq!(hash_presented(text), Some(hash));
    }
    assert_ne!(first_hash, second_hash);
}

#[test]
fn sec_net_12_same_entropy_same_token_no_hidden_source() {
    // Two sources that serve the same bytes give the same token: no clock, counter or OS
    // randomness enters the token besides the injected entropy.
    let a = Scripted {
        next: Mutex::new(7),
        requests: Mutex::new(Vec::new()),
    };
    let b = Scripted {
        next: Mutex::new(7),
        requests: Mutex::new(Vec::new()),
    };
    let (ta, ha) = McpToken::generate(&a);
    let (tb, hb) = McpToken::generate(&b);
    assert_eq!(ta.expose(), tb.expose());
    assert_eq!(ha, hb);
}
