//! The vault's scrubber (spec 04 §12.1, §12.4, §5 `SealMode`): values follow commits, superseded values are kept
//! for a while, seal modes, the pattern limit, and scoped sets are independent of seal.

use super::*;
use crate::error::LimitWhat;
use crate::events::SealMode;
use crate::scrub::ScrubConfig;

fn scrubbed(v: &Vault, text: &str) -> String {
    v.scrubber().scrub_str(text).0
}

#[tokio::test]
async fn scrub_vault_values_follow_commits() {
    let fx = Fx::new();
    let v = fx.init().await;
    assert!(v.scrubber().armed());
    put_bearer(&v, "a", "first-token-1", "https://a.example").await;
    assert_eq!(
        scrubbed(&v, "x first-token-1"),
        "x [REDACTED:vault://test/a]"
    );
    v.rotate(sc(1), &h("a"), bearer("second-token-2"), None)
        .await
        .unwrap();
    // The superseded value stays in the set for retain_superseded_ms (default 24 h).
    assert_eq!(
        scrubbed(&v, "first-token-1 second-token-2"),
        "[REDACTED:vault://test/a] [REDACTED:vault://test/a]"
    );
    fx.clock.advance_ms(86_400_000);
    assert_eq!(
        scrubbed(&v, "first-token-1 second-token-2"),
        "first-token-1 [REDACTED:vault://test/a]"
    );
    v.delete(sc(1), &h("a"), None).await.unwrap();
    assert_eq!(scrubbed(&v, "second-token-2"), "[REDACTED:vault://test/a]");
    fx.clock.advance_ms(86_400_000);
    assert_eq!(scrubbed(&v, "second-token-2"), "second-token-2");
    // A second process sees a commit at its next refresh.
    let other = fx.reopen().await;
    put_bearer(&v, "b", "third-token-3", "https://a.example").await;
    assert_eq!(scrubbed(&other, "third-token-3"), "third-token-3");
    other.refresh().await.unwrap();
    assert_eq!(
        scrubbed(&other, "third-token-3"),
        "[REDACTED:vault://test/b]"
    );
}

#[tokio::test]
async fn scrub_keep_vs_full_seal() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "kept-token-1", "https://a.example").await;
    let s = v.scrubber();
    let id = s.register_ephemeral("proxy:p1", "proxy-token-123".into(), i64::MAX);
    v.seal(SealMode::KeepScrubber);
    assert_state(&v, VaultState::Sealed);
    assert!(s.armed());
    assert_eq!(scrubbed(&v, "kept-token-1"), "[REDACTED:vault://test/a]");
    unseal(&v, PASS).await.unwrap();
    v.seal(SealMode::Full);
    assert!(!s.armed());
    assert_eq!(scrubbed(&v, "kept-token-1"), "kept-token-1");
    // Ephemeral values belong to running host processes and stay.
    assert_eq!(
        scrubbed(&v, "proxy-token-123"),
        "[REDACTED:ephemeral:proxy:p1]"
    );
    s.remove_ephemeral(id);
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::Sealed {
            mode: SealMode::Full
        }
    )));
    // Unseal re-arms it.
    unseal(&v, PASS).await.unwrap();
    assert!(s.armed());
    assert_eq!(scrubbed(&v, "kept-token-1"), "[REDACTED:vault://test/a]");
    // A seal of a vault that is not unsealed changes nothing.
    v.seal(SealMode::Full);
    let n = fx.events().len();
    v.seal(SealMode::Full);
    assert_eq!(fx.events().len(), n);
}

#[tokio::test]
async fn scoped_unaffected_by_seal() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "global-token-1", "https://a.example").await;
    let sc = v.scrubber().scoped("browser:s1").unwrap();
    sc.add(b"123456", T0 + 60_000).unwrap();
    v.seal(SealMode::Full);
    let out = sc.scrub_str("global-token-1 123456").0;
    assert_eq!(out, "global-token-1 [REDACTED:scoped:browser:s1]");
    v.seal(SealMode::KeepScrubber);
    unseal(&v, PASS).await.unwrap();
    v.seal(SealMode::KeepScrubber);
    let out = sc.scrub_str("global-token-1 123456").0;
    assert_eq!(
        out,
        "[REDACTED:vault://test/a] [REDACTED:scoped:browser:s1]"
    );
    assert_eq!(sc.len(), 1);
}

#[tokio::test]
async fn scrub_pattern_limit_refuses_the_commit() {
    // Patterns one value of this length makes.
    let probe = Fx::new().init().await;
    put_bearer(&probe, "a", "plain-token-0", "https://a.example").await;
    let one = probe.scrubber().pattern_count();
    let fx = Fx::new();
    let v = fx
        .open_with(VaultConfig {
            scrub: ScrubConfig {
                max_patterns: one + 1,
                ..ScrubConfig::default()
            },
            ..Fx::cfg()
        })
        .await;
    v.init(pass_slot(PASS)).await.unwrap();
    put_bearer(&v, "a", "plain-token-1", "https://a.example").await;
    let r = v
        .put(PutRequest {
            scope: sc(1),
            handle: h("b"),
            kind: SecretKind::BearerToken,
            material: bearer("other-token-2"),
            pins: vec![origin("https://a.example")],
            label: String::new(),
        })
        .await;
    assert_eq!(
        r.unwrap_err(),
        TijoriError::Limits(LimitWhat::ScrubPatterns)
    );
    // Replacing the value of the same handle does not count the old value twice.
    v.rotate(sc(1), &h("a"), bearer("plain-token-3"), None)
        .await
        .unwrap();
    assert!(v.list(None).await.unwrap().len() == 1);
}
