//! Red-team row of spec 14 §10 that the mem tenancy store proves in the fast tier (spec 11 §5.1, §10): SEC-CRD-04's
//! F tier. Its I tier runs against PostgreSQL in `daromadar-store-pg`.

use daromadar_types::canon::sha256;

use super::testkit::*;
use crate::store::{ApiTokenKind, Emit, NewApiToken, NewSession};

/// SEC-CRD-04 (F, mem): stored API tokens and sessions hold hashes only. The bearer and the cookie secret never
/// enter the store: no record field and no stored byte carries them, only their SHA-256, and the plaintext is no
/// lookup key.
#[tokio::test]
async fn sec_crd_04_stored_tokens_and_sessions_hold_hashes_only() {
    let store = store().await;
    let bearer = "dmd1_QmVhcmVyU2VjcmV0VGhhdE11c3ROb3RCZVN0b3JlZA";
    let cookie = "c2Vzc2lvbi1zZWNyZXQtdGhhdC1tdXN0LW5vdC1iZS1zdG9yZWQ";
    let t = NewApiToken {
        token_hash: sha256(bearer.as_bytes()),
        display_prefix: bearer[5..13].into(),
        ..token(51, 1, ApiTokenKind::LocalCli)
    };
    store.create_api_token(t, Emit::none()).await.unwrap();
    let s = NewSession {
        token_hash: sha256(cookie.as_bytes()),
        ..session(41, 1)
    };
    store.create_session(s, Emit::none()).await.unwrap();
    let dump = format!("{:?}", *store.state());
    for secret in [bearer, cookie, &bearer[5..], &cookie[8..]] {
        assert!(
            !dump.contains(secret),
            "the store holds no plaintext credential"
        );
    }
    let found = store
        .api_token_by_hash(&sha256(bearer.as_bytes()), T0)
        .await;
    assert!(found.unwrap().is_some());
    let found = store
        .session_by_token_hash(&sha256(cookie.as_bytes()), T0)
        .await;
    assert!(found.unwrap().is_some());
    let mut as_key = [0u8; 32];
    as_key.copy_from_slice(&bearer.as_bytes()[..32]);
    assert!(
        store
            .api_token_by_hash(&as_key, T0)
            .await
            .unwrap()
            .is_none()
    );
    as_key.copy_from_slice(&cookie.as_bytes()[..32]);
    assert!(
        store
            .session_by_token_hash(&as_key, T0)
            .await
            .unwrap()
            .is_none()
    );
}
