//! Use path tests (spec 04 §11, §12.8, §20): the kind × sink matrix, the normative order, the use gate, browser
//! fill checks, OAuth2 CAS, leak matchers and error rendering.

use std::sync::atomic::Ordering;

use super::*;
use crate::error::{FieldRejectReason, IntegrityWhat, LimitWhat};
use crate::events::UseDenyReason;
use crate::ids::HeaderName;
use crate::material::{TotpAlgorithm, TotpConfig};
use crate::secret::SecretBytes;
use crate::sinks::{
    BasicAuthSink, BrowserFillSink, BrowserFillTarget, EnvTarget, EnvVarSink, FieldRole,
    OAuth2RefreshSink, Sink, TotpSink,
};
use crate::vault::OAuth2Update;

const KINDS: [&str; 6] = ["bearer", "api", "basic", "web", "oauth", "opaque"];

fn totp() -> TotpConfig {
    TotpConfig {
        seed: SecretBytes::from(&b"12345678901234567890"[..]),
        algorithm: TotpAlgorithm::Sha1,
        digits: 6,
        period_s: 30,
    }
}

fn pins() -> Vec<PinSpec> {
    vec![
        origin("https://a.example"),
        PinSpec::EnvVar {
            name: "TOKEN".to_owned(),
        },
    ]
}

/// One secret of every kind in scope 1 (WebLogin with TOTP; OAuth2 with a live access token).
async fn put_all(v: &Vault) {
    let items: Vec<(&str, SecretKind, SecretMaterial)> = vec![
        ("bearer", SecretKind::BearerToken, bearer("bearer-token-1")),
        (
            "api",
            SecretKind::ApiKeyHeader {
                header: HeaderName::parse("x-api-key").unwrap(),
            },
            SecretMaterial::ApiKeyHeader {
                value: "api-key-value-1".into(),
            },
        ),
        (
            "basic",
            SecretKind::BasicAuth,
            SecretMaterial::BasicAuth {
                username: "alice".into(),
                password: "basic-password-1".into(),
            },
        ),
        (
            "web",
            SecretKind::WebLogin,
            SecretMaterial::WebLogin {
                username: "bob".into(),
                password: "web-password-1".into(),
                totp: Some(totp()),
            },
        ),
        (
            "oauth",
            SecretKind::OAuth2Refresh,
            SecretMaterial::OAuth2Refresh {
                client_id: "client-1".into(),
                client_secret: Some("client-secret-1".into()),
                refresh_token: "refresh-token-1".into(),
                access_token: Some("access-token-1".into()),
                access_expires_at_ms: Some(T0 + 60_000),
            },
        ),
        (
            "opaque",
            SecretKind::Opaque,
            SecretMaterial::Opaque {
                bytes: SecretBytes::from(&b"opaque-value-1"[..]),
            },
        ),
    ];
    for (name, kind, material) in items {
        v.put(PutRequest {
            scope: sc(1),
            handle: h(name),
            kind,
            material,
            pins: pins(),
            label: String::new(),
        })
        .await
        .unwrap();
    }
}

fn fill(role: FieldRole, input_type: &str) -> BrowserFillTarget {
    BrowserFillTarget {
        frame_url: "https://a.example/login".to_owned(),
        ancestor_urls: Vec::new(),
        form_action: Some("https://a.example/session".to_owned()),
        submit_override: None,
        role,
        input_type: input_type.to_owned(),
        document_id: "doc-1".to_owned(),
    }
}

fn req<T>(name: &str, target: T) -> UseRequest<T> {
    UseRequest {
        scope: sc(1),
        handle: h(name),
        target,
        correlation: None,
    }
}

fn http_t() -> HttpTarget {
    HttpTarget {
        url: "https://a.example/x".to_owned(),
        method: "POST".to_owned(),
    }
}

/// Whether `sink` releases `name` (`Ok(true)`), refuses it as a kind mismatch (`Ok(false)`), or fails otherwise.
async fn try_sink(v: &Vault, sink: &str, name: &str) -> Result<bool, TijoriError> {
    let r = match sink {
        "http_header" => {
            v.use_secret(HttpHeaderSink, req(name, http_t()), async |_d| ())
                .await
        }
        "basic_auth" => {
            v.use_secret(BasicAuthSink, req(name, http_t()), async |_d| ())
                .await
        }
        "browser_fill" => {
            v.use_secret(
                BrowserFillSink,
                req(name, fill(FieldRole::Password, "password")),
                async |_d| (),
            )
            .await
        }
        "totp" => {
            v.use_secret(
                TotpSink,
                req(name, fill(FieldRole::Otp, "tel")),
                async |_d| (),
            )
            .await
        }
        "env_var" => {
            v.use_secret(
                EnvVarSink,
                req(
                    name,
                    EnvTarget {
                        name: "TOKEN".to_owned(),
                    },
                ),
                async |_d| (),
            )
            .await
        }
        _ => {
            v.use_secret(OAuth2RefreshSink, req(name, http_t()), async |_d| ())
                .await
        }
    };
    match r {
        Ok(()) => Ok(true),
        Err(TijoriError::KindMismatch { .. }) => Ok(false),
        Err(e) => Err(e),
    }
}

#[tokio::test]
async fn kind_sink_matrix() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_all(&v).await;
    let sinks = [
        HttpHeaderSink::NAME,
        BasicAuthSink::NAME,
        BrowserFillSink::NAME,
        TotpSink::NAME,
        EnvVarSink::NAME,
        OAuth2RefreshSink::NAME,
    ];
    assert_eq!(
        sinks,
        [
            "http_header",
            "basic_auth",
            "browser_fill",
            "totp",
            "env_var",
            "oauth2_refresh"
        ]
    );
    // Rows: kinds; columns: sinks (spec 04 §11.1).
    let want: [[bool; 6]; 6] = [
        [true, false, false, false, true, false],
        [true, false, false, false, true, false],
        [false, true, false, false, false, false],
        [false, false, true, true, false, false],
        [true, false, false, false, false, true],
        [false, false, false, false, true, false],
    ];
    for (k, name) in KINDS.iter().enumerate() {
        for (s, sink) in sinks.iter().enumerate() {
            assert_eq!(
                try_sink(&v, sink, name).await.unwrap(),
                want[k][s],
                "{name} x {sink}"
            );
        }
    }
}

#[tokio::test]
async fn kind_sink_special_cells() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_all(&v).await;
    // WebLogin without TOTP → NoTotp at the kind step.
    v.cas_replace(
        sc(1),
        &h("web"),
        1,
        SecretMaterial::WebLogin {
            username: "bob".into(),
            password: "web-password-2".into(),
            totp: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        try_sink(&v, "totp", "web").await.unwrap_err(),
        TijoriError::NoTotp
    );
    // OAuth2 header: expired or absent access token.
    fx.clock.set_ms(T0 + 60_000);
    assert_eq!(
        try_sink(&v, "http_header", "oauth").await.unwrap_err(),
        TijoriError::AccessTokenExpired
    );
    fx.clock.set_ms(T0);
    // Opaque bytes that are not UTF-8 cannot become an environment variable.
    v.put(PutRequest {
        scope: sc(1),
        handle: h("binary"),
        kind: SecretKind::Opaque,
        material: SecretMaterial::Opaque {
            bytes: SecretBytes::from(&[0xff, 0xfe, 0xfd, 0xfc, 0xfb, 0xfa, 0xf9, 0xf8][..]),
        },
        pins: pins(),
        label: String::new(),
    })
    .await
    .unwrap();
    assert!(matches!(
        try_sink(&v, "env_var", "binary").await,
        Err(TijoriError::Unsupported(_))
    ));
}

#[tokio::test]
async fn deliveries_carry_the_right_values() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_all(&v).await;
    let r = v
        .use_secret(
            HttpHeaderSink,
            req("api", http_t()),
            async |d: crate::sinks::HeaderDelivery| {
                (d.name.as_str().to_owned(), d.value.expose().to_owned())
            },
        )
        .await
        .unwrap();
    assert_eq!(r, ("x-api-key".to_owned(), "api-key-value-1".to_owned()));
    let r = v
        .use_secret(
            HttpHeaderSink,
            req("oauth", http_t()),
            async |d: crate::sinks::HeaderDelivery| d.value.expose().to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(r, "Bearer access-token-1");
    let r = v
        .use_secret(
            BasicAuthSink,
            req("basic", http_t()),
            async |d: crate::sinks::HeaderDelivery| {
                (d.name.as_str().to_owned(), d.value.expose().to_owned())
            },
        )
        .await
        .unwrap();
    assert_eq!(
        r,
        (
            "authorization".to_owned(),
            "Basic YWxpY2U6YmFzaWMtcGFzc3dvcmQtMQ==".to_owned()
        )
    );
    let r = v
        .use_secret(
            BrowserFillSink,
            req("web", fill(FieldRole::Username, "email")),
            async |d: crate::sinks::FillDelivery| (d.role, d.value.expose().to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(r, (FieldRole::Username, "bob".to_owned()));
    fx.clock.set_ms(59_000);
    let r = v
        .use_secret(
            TotpSink,
            req("web", fill(FieldRole::Otp, "number")),
            async |d: crate::sinks::TotpDelivery| {
                (d.code.expose().to_owned(), d.step, d.valid_until_ms)
            },
        )
        .await
        .unwrap();
    assert_eq!(r, ("287082".to_owned(), 1, 60_000));
    fx.clock.set_ms(T0);
    let r = v
        .use_secret(
            EnvVarSink,
            req(
                "opaque",
                EnvTarget {
                    name: "TOKEN".to_owned(),
                },
            ),
            async |d: crate::sinks::EnvDelivery| (d.name.clone(), d.value.expose().to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(r, ("TOKEN".to_owned(), "opaque-value-1".to_owned()));
    let r = v
        .use_secret(
            OAuth2RefreshSink,
            req("oauth", http_t()),
            async |d: crate::sinks::OAuth2RefreshDelivery| {
                (
                    d.version,
                    d.client_id.expose().to_owned(),
                    d.client_secret.as_ref().map(|s| s.expose().to_owned()),
                    d.refresh_token.expose().to_owned(),
                )
            },
        )
        .await
        .unwrap();
    assert_eq!(
        r,
        (
            1,
            "client-1".to_owned(),
            Some("client-secret-1".to_owned()),
            "refresh-token-1".to_owned()
        )
    );
    let used = fx
        .events()
        .iter()
        .filter(|e| matches!(e, VaultEvent::SecretUsed { .. }))
        .count();
    assert_eq!(used, 7);
}

#[tokio::test]
async fn env_target_checks() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_all(&v).await;
    let env = |n: &str| req("bearer", EnvTarget { name: n.to_owned() });
    assert!(matches!(
        v.use_secret(EnvVarSink, env("OTHER"), async |_d| ()).await,
        Err(TijoriError::PinViolation { target_origin, .. }) if target_origin == "env:OTHER"
    ));
    assert!(matches!(
        v.use_secret(EnvVarSink, env("bad name"), async |_d| ())
            .await,
        Err(TijoriError::TargetRejected { .. })
    ));
}

#[tokio::test]
async fn non_utf8_opaque_is_refused_before_the_gate() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.put(PutRequest {
        scope: sc(1),
        handle: h("bin"),
        kind: SecretKind::Opaque,
        material: SecretMaterial::Opaque {
            bytes: SecretBytes::from(&[0xff, 0xfe, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46][..]),
        },
        pins: pins(),
        label: String::new(),
    })
    .await
    .unwrap();
    let called = std::sync::atomic::AtomicBool::new(false);
    let r = v
        .use_secret(
            EnvVarSink,
            req(
                "bin",
                EnvTarget {
                    name: "TOKEN".to_owned(),
                },
            ),
            async |_d| called.store(true, Ordering::SeqCst),
        )
        .await;
    assert_eq!(
        r,
        Err(TijoriError::Unsupported("opaque value is not UTF-8"))
    );
    // The gate never recorded a use that could not be delivered.
    assert!(fx.gate.seen.lock().unwrap().is_empty());
    assert!(!called.load(Ordering::SeqCst));
}

#[test]
fn delivery_failures_are_caught_before_the_gate() {
    use crate::sinks::{DeliverCtx, token};
    let ctx = |material, kind_param, now_ms| DeliverCtx {
        material,
        kind_param,
        version: 1,
        now_ms,
    };
    let web = |digits| SecretMaterial::WebLogin {
        username: "user".into(),
        password: "password".into(),
        totp: Some(TotpConfig {
            seed: SecretBytes::from(&b"12345678901234567890"[..]),
            algorithm: TotpAlgorithm::Sha1,
            digits,
            period_s: 30,
        }),
    };
    // TOTP: a configuration outside RFC 6238's bounds, or a negative time.
    let bad = web(5);
    assert!(TotpSink::check_material(&ctx(&bad, "totp", T0), token()).is_err());
    let good = web(6);
    assert!(TotpSink::check_material(&ctx(&good, "totp", -1), token()).is_err());
    assert!(TotpSink::check_material(&ctx(&good, "totp", T0), token()).is_ok());
    let none = SecretMaterial::WebLogin {
        username: "user".into(),
        password: "password".into(),
        totp: None,
    };
    assert_eq!(
        TotpSink::check_material(&ctx(&none, "", T0), token()),
        Err(TijoriError::NoTotp)
    );
    // An API-key header whose stored header name does not parse.
    let api = SecretMaterial::ApiKeyHeader {
        value: "api-key-value".into(),
    };
    assert_eq!(
        HttpHeaderSink::check_material(&ctx(&api, "bad header", T0), token()),
        Err(TijoriError::Integrity(IntegrityWhat::Payload))
    );
    assert!(HttpHeaderSink::check_material(&ctx(&api, "x-api-key", T0), token()).is_ok());
    // Every other sink's material check accepts what its kind check let through.
    let opaque = SecretMaterial::Opaque {
        bytes: SecretBytes::from(&b"text"[..]),
    };
    assert!(EnvVarSink::check_material(&ctx(&opaque, "", T0), token()).is_ok());
}

#[tokio::test]
async fn use_path_order() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_all(&v).await;
    let before = v.aead_counts();
    fx.obs.clear();
    // Kind mismatch and pin violation touch no ciphertext and emit UseDenied.
    assert!(matches!(
        v.use_secret(BasicAuthSink, req("bearer", http_t()), async |_d| ())
            .await,
        Err(TijoriError::KindMismatch {
            kind: "bearer",
            sink: "basic_auth"
        })
    ));
    assert!(matches!(
        header(&v, "bearer", "https://evil.example/").await,
        Err(TijoriError::PinViolation {
            handle: Some(_),
            sink: Some("http_header"),
            ..
        })
    ));
    assert!(matches!(
        header(&v, "bearer", "not a url").await,
        Err(TijoriError::TargetRejected { .. })
    ));
    assert_eq!(
        header(&v, "missing", "https://a.example/")
            .await
            .unwrap_err(),
        TijoriError::NotFound
    );
    assert_eq!(v.aead_counts(), before);
    let reasons: Vec<UseDenyReason> = fx
        .events()
        .iter()
        .filter_map(|e| match e {
            VaultEvent::UseDenied { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(
        reasons,
        vec![
            UseDenyReason::KindMismatch,
            UseDenyReason::PinViolation,
            UseDenyReason::TargetRejected,
            UseDenyReason::NotFound
        ]
    );
    // A tampered row pin that passes the pin check fails at the DEK unwrap with zero payload decrypts.
    let vid = Fx::vid(&v);
    fx.store
        .tamper_version(vid, sc(1), &h("bearer"), 1, |r| {
            r.as_mut().unwrap().pins = vec!["https://evil.example:443".to_owned()];
        })
        .await;
    let (u0, d0) = v.aead_counts();
    assert_eq!(
        header(&v, "bearer", "https://evil.example/")
            .await
            .unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::DekWrap)
    );
    assert_eq!(v.aead_counts(), (u0 + 1, d0));
    // Long correlation strings are refused up front.
    let mut r = http("bearer", "https://a.example/");
    r.correlation = Some("c".repeat(129));
    assert_eq!(
        v.use_secret(HttpHeaderSink, r, async |_d| ())
            .await
            .unwrap_err(),
        TijoriError::Limits(LimitWhat::Correlation)
    );
}

/// The integrity alarms and use denials recorded since the last clear.
fn step4_events(fx: &Fx) -> (Vec<IntegrityWhat>, Vec<UseDenyReason>) {
    let ev = fx.events();
    let alarms = ev
        .iter()
        .filter_map(|e| match e {
            VaultEvent::IntegrityAlarm { what, .. } => Some(*what),
            _ => None,
        })
        .collect();
    let denied = ev
        .iter()
        .filter_map(|e| match e {
            VaultEvent::UseDenied { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect();
    (alarms, denied)
}

/// §9.4 and §11.2 step 4: the current version row deleted without a commit is `Integrity(VersionRow)` with no
/// AEAD work; the handle is not marked corrupt, so it works again once the row is back.
#[tokio::test]
async fn use_with_current_row_missing_is_integrity() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let vid = Fx::vid(&v);
    let mut saved = None;
    fx.store
        .tamper_version(vid, sc(1), &h("a"), 1, |r| saved = r.take())
        .await;
    fx.obs.clear();
    let before = v.aead_counts();
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::VersionRow)
    );
    assert_eq!(v.aead_counts(), before);
    assert_eq!(
        step4_events(&fx),
        (
            vec![IntegrityWhat::VersionRow],
            vec![UseDenyReason::Integrity]
        )
    );
    assert!(v.with_live(|l| l.corrupt.is_empty()).unwrap());
    assert_state(&v, VaultState::Unsealed);
    fx.store
        .tamper_version(vid, sc(1), &h("a"), 1, |r| *r = saved)
        .await;
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
}

/// §9.4 "row present and not destroyed": the current row destroyed in place without a commit is
/// `Integrity(VersionRow)`, not a retry.
#[tokio::test]
async fn use_with_current_row_destroyed_in_place_is_integrity() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    fx.store
        .tamper_version(Fx::vid(&v), sc(1), &h("a"), 1, |r| {
            let row = r.as_mut().unwrap();
            row.sealed = None;
            row.destroyed_at_ms = Some(T0);
        })
        .await;
    fx.obs.clear();
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::VersionRow)
    );
    assert_eq!(
        step4_events(&fx),
        (
            vec![IntegrityWhat::VersionRow],
            vec![UseDenyReason::Integrity]
        )
    );
}

#[tokio::test]
async fn use_gate_receives_delivered_version() {
    let fx = Fx::new();
    let a = fx.init().await;
    put_bearer(&a, "a", "secret-token-v1", "https://a.example").await;
    let listed = a.list(None).await.unwrap();
    assert_eq!(listed[0].current_version, 1);
    // Another process rotates between the host's list and the use.
    let b = fx.reopen().await;
    b.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    assert_eq!(
        header(&a, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-v2"
    );
    let seen = fx.gate.seen.lock().unwrap().clone();
    assert_eq!(
        seen.last().unwrap(),
        &(2, "http_header", "https://a.example:443".to_owned())
    );
}

#[tokio::test]
async fn use_gate_failure_releases_nothing() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_all(&v).await;
    fx.gate.fail.store(true, Ordering::SeqCst);
    fx.obs.clear();
    let called = std::sync::atomic::AtomicU32::new(0);
    let mark = || {
        called.fetch_add(1, Ordering::SeqCst);
    };
    let cases: [(&str, &str); 6] = [
        ("http_header", "bearer"),
        ("basic_auth", "basic"),
        ("browser_fill", "web"),
        ("totp", "web"),
        ("env_var", "opaque"),
        ("oauth2_refresh", "oauth"),
    ];
    for (sink, name) in cases {
        let r = match sink {
            "http_header" => {
                v.use_secret(HttpHeaderSink, req(name, http_t()), async |_d| mark())
                    .await
            }
            "basic_auth" => {
                v.use_secret(BasicAuthSink, req(name, http_t()), async |_d| mark())
                    .await
            }
            "browser_fill" => {
                v.use_secret(
                    BrowserFillSink,
                    req(name, fill(FieldRole::Password, "password")),
                    async |_d| mark(),
                )
                .await
            }
            "totp" => {
                v.use_secret(
                    TotpSink,
                    req(name, fill(FieldRole::Otp, "text")),
                    async |_d| mark(),
                )
                .await
            }
            "env_var" => {
                v.use_secret(
                    EnvVarSink,
                    req(
                        name,
                        EnvTarget {
                            name: "TOKEN".to_owned(),
                        },
                    ),
                    async |_d| mark(),
                )
                .await
            }
            _ => {
                v.use_secret(OAuth2RefreshSink, req(name, http_t()), async |_d| mark())
                    .await
            }
        };
        assert_eq!(r.unwrap_err(), TijoriError::AuditUnavailable, "{sink}");
    }
    assert_eq!(
        v.leak_matcher(sc(1), &h("bearer")).await.unwrap_err(),
        TijoriError::AuditUnavailable
    );
    assert_eq!(called.load(Ordering::SeqCst), 0);
    let ev = fx.events();
    assert!(
        !ev.iter()
            .any(|e| matches!(e, VaultEvent::SecretUsed { .. }))
    );
    let denied = ev
        .iter()
        .filter(|e| {
            matches!(
                e,
                VaultEvent::UseDenied {
                    reason: UseDenyReason::AuditUnavailable,
                    ..
                }
            )
        })
        .count();
    assert_eq!(denied, 7);
}

#[tokio::test]
async fn browser_fill_checks() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.put(PutRequest {
        scope: sc(1),
        handle: h("web"),
        kind: SecretKind::WebLogin,
        material: SecretMaterial::WebLogin {
            username: "bob".into(),
            password: "web-password-1".into(),
            totp: Some(totp()),
        },
        pins: vec![
            origin("https://login.example/auth"),
            origin("https://sso.example"),
        ],
        label: String::new(),
    })
    .await
    .unwrap();
    let base = || BrowserFillTarget {
        frame_url: "https://login.example/auth/signin".to_owned(),
        ancestor_urls: Vec::new(),
        form_action: Some("https://sso.example/post".to_owned()),
        submit_override: Some("https://login.example/other-path".to_owned()),
        role: FieldRole::Password,
        input_type: "password".to_owned(),
        document_id: "d".to_owned(),
    };
    let run = |t: BrowserFillTarget| async {
        v.use_secret(
            BrowserFillSink,
            req("web", t),
            async |d: crate::sinks::FillDelivery| d.value.expose().len(),
        )
        .await
    };
    // All good: top-level, empty ancestors; the form action may use another pinned origin, path prefix ignored.
    assert_eq!(run(base()).await.unwrap(), "web-password-1".len());
    let field = |reason| Err(TijoriError::FieldRejected { reason });
    let cases: Vec<(BrowserFillTarget, Result<usize, TijoriError>)> = vec![
        // Cross-origin child frame: a login frame inside a foreign top page.
        (
            BrowserFillTarget {
                ancestor_urls: vec!["https://evil.example/".to_owned()],
                ..base()
            },
            field(FieldRejectReason::AncestorOrigin),
        ),
        (
            BrowserFillTarget {
                ancestor_urls: vec!["https://login.example:8443/".to_owned()],
                ..base()
            },
            field(FieldRejectReason::AncestorOrigin),
        ),
        (
            BrowserFillTarget {
                ancestor_urls: vec!["::".to_owned()],
                ..base()
            },
            field(FieldRejectReason::AncestorOrigin),
        ),
        (
            BrowserFillTarget {
                form_action: Some("https://evil.example/steal".to_owned()),
                ..base()
            },
            field(FieldRejectReason::FormAction),
        ),
        (
            BrowserFillTarget {
                form_action: Some("not a url".to_owned()),
                ..base()
            },
            field(FieldRejectReason::FormAction),
        ),
        (
            BrowserFillTarget {
                submit_override: Some("https://evil.example/steal".to_owned()),
                ..base()
            },
            field(FieldRejectReason::SubmitOverride),
        ),
        (
            BrowserFillTarget {
                form_action: Some("JavaScript:alert(1)".to_owned()),
                ..base()
            },
            field(FieldRejectReason::JavascriptAction),
        ),
        (
            BrowserFillTarget {
                submit_override: Some("javascript:void(0)".to_owned()),
                ..base()
            },
            field(FieldRejectReason::JavascriptAction),
        ),
        (
            BrowserFillTarget {
                input_type: "text".to_owned(),
                ..base()
            },
            field(FieldRejectReason::InputType),
        ),
        (
            BrowserFillTarget {
                role: FieldRole::Username,
                input_type: "password".to_owned(),
                ..base()
            },
            field(FieldRejectReason::InputType),
        ),
        (
            BrowserFillTarget {
                role: FieldRole::Otp,
                input_type: "tel".to_owned(),
                ..base()
            },
            field(FieldRejectReason::RoleSink),
        ),
    ];
    for (t, want) in cases {
        assert_eq!(run(t.clone()).await, want, "{t:?}");
    }
    // Path-prefix mismatch on the frame is a pin violation.
    assert!(matches!(
        run(BrowserFillTarget {
            frame_url: "https://login.example/admin".to_owned(),
            ..base()
        })
        .await,
        Err(TijoriError::PinViolation { .. })
    ));
    // Same-origin ancestors are fine.
    assert!(
        run(BrowserFillTarget {
            ancestor_urls: vec![
                "https://login.example/".to_owned(),
                "https://login.example/auth/frame".to_owned()
            ],
            ..base()
        })
        .await
        .is_ok()
    );
    // TOTP role checks: otp field types; a password role on the TOTP sink is refused.
    for (ty, ok) in [
        ("text", true),
        ("tel", true),
        ("number", true),
        ("password", true),
        ("email", false),
    ] {
        let t = BrowserFillTarget {
            role: FieldRole::Otp,
            input_type: ty.to_owned(),
            ..base()
        };
        assert_eq!(
            v.use_secret(TotpSink, req("web", t), async |_d| ())
                .await
                .is_ok(),
            ok,
            "{ty}"
        );
    }
    assert_eq!(
        v.use_secret(TotpSink, req("web", base()), async |_d| ())
            .await
            .unwrap_err(),
        TijoriError::FieldRejected {
            reason: FieldRejectReason::RoleSink
        }
    );
    for ty in ["text", "email", "tel", ""] {
        let t = BrowserFillTarget {
            role: FieldRole::Username,
            input_type: ty.to_owned(),
            ..base()
        };
        assert!(run(t).await.is_ok(), "{ty}");
    }
}

/// An OAuth2 secret at version 3 (two rotations after the put), and a bearer secret.
async fn oauth_v3(fx: &Fx) -> Vault {
    let a = fx.init().await;
    put_bearer(&a, "bearer", "bearer-token-1", "https://a.example").await;
    let material = |refresh: &str| SecretMaterial::OAuth2Refresh {
        client_id: "client-1".into(),
        client_secret: None,
        refresh_token: refresh.into(),
        access_token: None,
        access_expires_at_ms: None,
    };
    a.put(PutRequest {
        scope: sc(1),
        handle: h("oauth"),
        kind: SecretKind::OAuth2Refresh,
        material: material("refresh-token-1"),
        pins: pins(),
        label: String::new(),
    })
    .await
    .unwrap();
    a.rotate(sc(1), &h("oauth"), material("refresh-token-2"), None)
        .await
        .unwrap();
    a.cas_replace(sc(1), &h("oauth"), 2, material("refresh-token-3"))
        .await
        .unwrap();
    a
}

fn upd(t: &str, refresh: Option<&str>) -> OAuth2Update {
    OAuth2Update {
        access_token: t.into(),
        access_expires_at_ms: Some(T0 + 1000),
        refresh_token: refresh.map(SecretString::from),
    }
}

#[tokio::test]
async fn oauth2_cas() {
    let fx = Fx::new();
    let a = oauth_v3(&fx).await;
    let b = fx.reopen().await;
    let oauth = h("oauth");
    let (ra, rb) = tokio::join!(
        a.oauth2_commit_refresh(
            sc(1),
            &oauth,
            3,
            upd("access-from-a", Some("refresh-from-a"))
        ),
        b.oauth2_commit_refresh(sc(1), &oauth, 3, upd("access-from-b", None)),
    );
    let (ok, lost) = if ra.is_ok() { (ra, rb) } else { (rb, ra) };
    assert_eq!(ok.unwrap(), 4);
    assert_eq!(
        lost.unwrap_err(),
        TijoriError::VersionConflict { current: 4 }
    );
    // The loser re-reads and uses the winner's access token.
    for v in [&a, &b] {
        let tok = v
            .use_secret(
                HttpHeaderSink,
                req("oauth", http_t()),
                async |d: crate::sinks::HeaderDelivery| d.value.expose().to_owned(),
            )
            .await
            .unwrap();
        assert!(tok == "Bearer access-from-a" || tok == "Bearer access-from-b");
    }
    assert!(matches!(
        a.oauth2_commit_refresh(sc(1), &h("bearer"), 1, upd("x", None))
            .await,
        Err(TijoriError::KindMismatch { .. })
    ));
}

#[tokio::test]
async fn oauth2_access_expiry_and_kept_refresh_token() {
    let fx = Fx::new();
    let a = oauth_v3(&fx).await;
    // No access token yet: the header sink refuses before the use gate runs.
    let gate_calls = fx.gate.seen.lock().unwrap().len();
    assert_eq!(
        try_sink(&a, "http_header", "oauth").await.unwrap_err(),
        TijoriError::AccessTokenExpired
    );
    assert_eq!(fx.gate.seen.lock().unwrap().len(), gate_calls);
    a.oauth2_commit_refresh(sc(1), &h("oauth"), 3, upd("access-4", None))
        .await
        .unwrap();
    assert!(try_sink(&a, "http_header", "oauth").await.unwrap());
    // Access token expiry.
    fx.clock.set_ms(T0 + 1000);
    assert_eq!(
        try_sink(&a, "http_header", "oauth").await.unwrap_err(),
        TijoriError::AccessTokenExpired
    );
    // A None refresh token keeps the old one; the delivery names the version it belongs to.
    a.oauth2_commit_refresh(sc(1), &h("oauth"), 4, upd("access-5", None))
        .await
        .unwrap();
    let rt = a
        .use_secret(
            OAuth2RefreshSink,
            req("oauth", http_t()),
            async |d: crate::sinks::OAuth2RefreshDelivery| {
                (d.version, d.refresh_token.expose().to_owned())
            },
        )
        .await
        .unwrap();
    assert_eq!(rt, (5, "refresh-token-3".to_owned()));
    // A new refresh token replaces it.
    a.oauth2_commit_refresh(
        sc(1),
        &h("oauth"),
        5,
        upd("access-6", Some("refresh-token-6")),
    )
    .await
    .unwrap();
    let rt = a
        .use_secret(
            OAuth2RefreshSink,
            req("oauth", http_t()),
            async |d: crate::sinks::OAuth2RefreshDelivery| d.refresh_token.expose().to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(rt, "refresh-token-6");
}

#[tokio::test]
async fn leak_matcher_vault() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "leaked-token-v1", "https://a.example").await;
    v.rotate(sc(1), &h("a"), bearer("leaked-token-v2"), None)
        .await
        .unwrap();
    fx.obs.clear();
    let m = v.leak_matcher(sc(1), &h("a")).await.unwrap();
    assert!(m.find(b"x leaked-token-v1 y").is_empty());
    assert_eq!(m.find(b"x leaked-token-v2 y").len(), 1);
    assert!(format!("{m:?}").contains("patterns"));
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::SecretUsed { sink: "leak_scan", target_origin, .. } if target_origin.is_empty()
    )));
    v.seal(crate::events::SealMode::KeepScrubber);
    assert_eq!(
        v.leak_matcher(sc(1), &h("a")).await.unwrap_err(),
        TijoriError::Sealed
    );
}

#[tokio::test]
async fn mutation_errors() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let again = v
        .put(PutRequest {
            scope: sc(1),
            handle: h("a"),
            kind: SecretKind::BearerToken,
            material: bearer("x-x-x-x-x-x"),
            pins: vec![origin("https://a.example")],
            label: String::new(),
        })
        .await;
    assert_eq!(again.unwrap_err(), TijoriError::AlreadyExists);
    let mk = |label: String, pins: Vec<PinSpec>, material| PutRequest {
        scope: sc(1),
        handle: h("b"),
        kind: SecretKind::BearerToken,
        material,
        pins,
        label,
    };
    assert_eq!(
        v.put(mk(
            "l".repeat(201),
            vec![origin("https://a.example")],
            bearer("t")
        ))
        .await
        .unwrap_err(),
        TijoriError::Limits(LimitWhat::Label)
    );
    assert_eq!(
        v.put(mk(String::new(), vec![], bearer("t")))
            .await
            .unwrap_err(),
        TijoriError::InvalidPin(crate::error::PinError::NoPins)
    );
    assert!(matches!(
        v.put(mk(
            String::new(),
            vec![origin("https://a.example")],
            SecretMaterial::Opaque {
                bytes: SecretBytes::from(&b"x"[..])
            }
        ))
        .await,
        Err(TijoriError::InvalidInput(_))
    ));
    assert_eq!(
        v.rotate(sc(1), &h("a"), bearer("t2"), Some(7))
            .await
            .unwrap_err(),
        TijoriError::VersionConflict { current: 1 }
    );
    assert_eq!(
        v.rotate(sc(1), &h("zz"), bearer("t2"), None)
            .await
            .unwrap_err(),
        TijoriError::NotFound
    );
    assert!(matches!(
        v.rotate(
            sc(1),
            &h("a"),
            SecretMaterial::BasicAuth {
                username: "u".into(),
                password: "p".into()
            },
            None
        )
        .await,
        Err(TijoriError::InvalidInput(_))
    ));
    assert_eq!(
        v.repin(
            sc(1),
            &h("a"),
            vec![origin("https://b.example")],
            Some("x".repeat(201)),
            None
        )
        .await
        .unwrap_err(),
        TijoriError::Limits(LimitWhat::Label)
    );
    // Repin keeps the material and the label unless a new one is given.
    assert_eq!(
        v.repin(
            sc(1),
            &h("a"),
            vec![origin("https://b.example")],
            None,
            Some(1)
        )
        .await
        .unwrap(),
        2
    );
    assert_eq!(
        header(&v, "a", "https://b.example/").await.unwrap(),
        "Bearer secret-token-v1"
    );
    assert!(header(&v, "a", "https://a.example/").await.is_err());
    assert_eq!(v.describe(sc(1), &h("a")).await.unwrap().label, "label a");
    v.repin(
        sc(1),
        &h("a"),
        vec![origin("https://b.example")],
        Some("new".to_owned()),
        None,
    )
    .await
    .unwrap();
    assert_eq!(v.describe(sc(1), &h("a")).await.unwrap().label, "new");
    v.delete(sc(1), &h("a"), Some(3)).await.unwrap();
    assert_eq!(
        v.delete(sc(1), &h("a"), None).await.unwrap_err(),
        TijoriError::Tombstoned
    );
    assert_eq!(
        v.rotate(sc(1), &h("a"), bearer("t"), None)
            .await
            .unwrap_err(),
        TijoriError::Tombstoned
    );
    // A tombstoned head is revived at last + 1.
    assert_eq!(
        put_bearer(&v, "a", "secret-token-v4", "https://a.example").await,
        4
    );
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-v4"
    );
}

#[tokio::test]
async fn errors_never_contain_secrets() {
    use crate::error::*;
    let planted = ["PLANTED-SECRET-1", "hunter2hunter2", "cGxhbnRlZA"];
    let h0 = h("a");
    let errors = vec![
        TijoriError::Uninitialized,
        TijoriError::AlreadyInitialized,
        TijoriError::Sealed,
        TijoriError::Quarantined(QuarantineReason::RollbackDetected),
        TijoriError::BadCredential,
        TijoriError::UnsealThrottled { retry_after_ms: 5 },
        TijoriError::KdfParamsOutOfBounds,
        TijoriError::InvalidHandle,
        TijoriError::InvalidHostKeyLabel,
        TijoriError::InvalidPin(PinError::Userinfo),
        TijoriError::NotFound,
        TijoriError::AlreadyExists,
        TijoriError::Tombstoned,
        TijoriError::KindMismatch {
            kind: "bearer",
            sink: "totp",
        },
        TijoriError::TargetRejected {
            reason: TargetRejectReason::Userinfo,
            target_origin: "https://a.example:443".to_owned(),
        },
        TijoriError::PinViolation {
            handle: Some(h0.clone()),
            sink: Some("http_header"),
            target_origin: "https://a.example:443".to_owned(),
        },
        TijoriError::PinViolation {
            handle: None,
            sink: None,
            target_origin: String::new(),
        },
        TijoriError::FieldRejected {
            reason: FieldRejectReason::FormAction,
        },
        TijoriError::NoTotp,
        TijoriError::AccessTokenExpired,
        TijoriError::VersionConflict { current: 2 },
        TijoriError::Integrity(IntegrityWhat::DekWrap),
        TijoriError::CheckpointLagging,
        TijoriError::AuditUnavailable,
        TijoriError::Limits(LimitWhat::ScrubPatterns),
        TijoriError::Unsupported("x"),
        TijoriError::FeatureDisabled("age"),
        TijoriError::Entropy,
        TijoriError::Keychain(KeychainErrorKind::Locked),
        TijoriError::Age(AgeErrorKind::Io(std::io::ErrorKind::Other)),
        TijoriError::Store(StoreError::Corrupt("rewrap precondition".to_owned())),
        TijoriError::InvalidInput("header name"),
        TijoriError::from(StoreError::CounterMismatch { actual: 3 }),
        TijoriError::from(PinError::NoPins),
    ];
    // Produce real errors from operations that held a planted secret, too.
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", planted[0], "https://a.example").await;
    let mut all = errors;
    all.push(
        header(&v, "a", &format!("https://evil.example/?t={}", planted[0]))
            .await
            .unwrap_err(),
    );
    all.push(
        header(&v, "a", &format!("https://u:{}@a.example/", planted[1]))
            .await
            .unwrap_err(),
    );
    all.push(unseal(&v, planted[1]).await.unwrap_err());
    for e in &all {
        for s in [format!("{e}"), format!("{e:?}")] {
            for p in planted {
                assert!(!s.contains(p), "{s}");
            }
        }
    }
    // Every UseDenyReason, and every event the operations above emitted.
    for r in [
        UseDenyReason::Sealed,
        UseDenyReason::Quarantined,
        UseDenyReason::NotFound,
        UseDenyReason::Tombstoned,
        UseDenyReason::KindMismatch,
        UseDenyReason::TargetRejected,
        UseDenyReason::PinViolation,
        UseDenyReason::FieldRejected,
        UseDenyReason::Integrity,
        UseDenyReason::AuditUnavailable,
    ] {
        assert!(!format!("{r:?}").contains(planted[0]));
    }
    for ev in fx.events() {
        let s = format!("{ev:?}");
        for p in planted {
            assert!(!s.contains(p), "{s}");
        }
    }
    assert!(!format!("{:?}", UseGateError).is_empty());
    assert_eq!(UseGateError.to_string(), "use gate refused");
    for r in [
        QuarantineReason::RollbackDetected,
        QuarantineReason::CheckpointMissing,
        QuarantineReason::CheckpointInvalid,
        QuarantineReason::VaultMacInvalid,
        QuarantineReason::HeadMacInvalid,
        QuarantineReason::UnknownSlot,
        QuarantineReason::SlotSetChanged,
    ] {
        assert!(!r.code().is_empty());
    }
}
