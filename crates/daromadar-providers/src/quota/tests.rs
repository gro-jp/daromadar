//! Spec 05 Tests "Quota state machine" (the pure half): every cell of §10.3, lazy expiry, the backoff
//! and cooldown doubling with their caps, the reset after a successful turn, the effective state, the
//! blocked-until time and the lockdown rule. The store half runs in the contract cases.

use super::*;

const NOW: EpochMs = 1_767_225_600_000;
const COOLDOWN: CooldownPolicy = CooldownPolicy {
    base_ms: 900_000,
    cap_ms: 14_400_000,
};

fn claude() -> ProviderId {
    ProviderId::claude()
}

/// A row in `state`, unexpired (reset and backoff one hour ahead).
fn row(state: ProviderState) -> ProviderStatusRow {
    let mut r = ProviderStatusRow::available(claude(), StatusWindow::Provider, NOW - 10);
    r.state = state;
    match state {
        ProviderState::Exhausted => r.resets_at_ms = Some(NOW + 3_600_000),
        ProviderState::Backoff => {
            r.backoff_until_ms = Some(NOW + 3_600_000);
            r.consecutive_failures = 2;
        }
        ProviderState::AuthRequired => r.last_error_class = Some(ProviderErrorClass::AuthRequired),
        ProviderState::Uncertified => r.last_error_class = Some(ProviderErrorClass::ConfigDrift),
        _ => {}
    }
    r
}

fn obs(status: RlStatus, resets_at_ms: Option<EpochMs>) -> StatusEvent {
    StatusEvent::RateLimit {
        obs: RateLimitObservation {
            window: QuotaWindow::FiveHour,
            status,
            utilization: Some(0.5),
            resets_at_ms,
            source: RlSource::RateLimitEvent,
            observed_at_ms: NOW,
        },
        cooldown: COOLDOWN,
    }
}

/// The eleven event columns of §10.3 in order (config split into off and on).
fn columns() -> Vec<(&'static str, StatusEvent)> {
    vec![
        ("rl allowed", obs(RlStatus::Allowed, Some(NOW + 60_000))),
        (
            "rl warning",
            obs(RlStatus::AllowedWarning, Some(NOW + 60_000)),
        ),
        ("rl rejected", obs(RlStatus::Rejected, Some(NOW + 60_000))),
        (
            "quota error text",
            StatusEvent::QuotaErrorText {
                window: QuotaWindow::Unknown,
                resets_at_ms: Some(NOW + 60_000),
                cooldown: COOLDOWN,
            },
        ),
        ("turn ok", StatusEvent::TurnOk),
        (
            "transient",
            StatusEvent::TransientError {
                class: ProviderErrorClass::Transient,
            },
        ),
        (
            "auth failure",
            StatusEvent::AuthFailure {
                class: ProviderErrorClass::AuthRequired,
            },
        ),
        (
            "gate fail",
            StatusEvent::GateFailed {
                class: ProviderErrorClass::ConfigDrift,
                canary: false,
            },
        ),
        (
            "self-test pass",
            StatusEvent::SelfTestPassed { canary: true },
        ),
        ("login ok", StatusEvent::LoginOk),
        ("config off", StatusEvent::ConfigOff),
        ("config on", StatusEvent::ConfigOn),
    ]
}

/// The state after the event: the written row's, or the old one for a "–" cell or a no-op.
fn after(r: &ProviderStatusRow, e: &StatusEvent) -> ProviderState {
    transition(r, e, NOW).map_or(r.state, |n| n.state)
}

#[test]
fn every_cell_of_the_state_table() {
    use ProviderState::{
        AuthRequired as Au, Available as Av, Backoff as Bo, Disabled as Di, Exhausted as Ex,
        Uncertified as Un, Warning as Wa,
    };
    // Columns: rl allowed, rl warning, rl rejected, quota text, turn ok, transient, auth failure,
    // gate fail, self-test pass, login ok, config off, config on.
    let table: [(ProviderState, [ProviderState; 12]); 7] = [
        (Av, [Av, Wa, Ex, Ex, Av, Bo, Au, Un, Av, Av, Di, Av]),
        (Wa, [Av, Wa, Ex, Ex, Wa, Bo, Au, Un, Wa, Wa, Di, Wa]),
        (Ex, [Av, Wa, Ex, Ex, Av, Ex, Au, Un, Ex, Ex, Di, Ex]),
        (Bo, [Av, Wa, Ex, Ex, Av, Bo, Au, Un, Bo, Bo, Di, Bo]),
        (Au, [Au, Au, Au, Au, Av, Au, Au, Un, Au, Av, Di, Au]),
        (Un, [Un, Un, Un, Un, Un, Un, Un, Un, Av, Un, Di, Un]),
        (Di, [Di, Di, Di, Di, Di, Di, Di, Di, Di, Di, Di, Un]),
    ];
    let cols = columns();
    for (state, expected) in table {
        let r = row(state);
        for ((name, event), want) in cols.iter().zip(expected) {
            assert_eq!(after(&r, event), want, "{state} × {name}");
        }
    }
    // The "–" cells write nothing.
    for (state, idx) in [
        (Au, 0),
        (Au, 3),
        (Un, 0),
        (Un, 4),
        (Un, 5),
        (Di, 6),
        (Di, 8),
        (Di, 10),
    ] {
        assert_eq!(
            transition(&row(state), &cols[idx].1, NOW),
            None,
            "{state} × {}",
            cols[idx].0
        );
    }
}

#[test]
fn exhausted_rejection_updates_reset_and_backoff_counts_failures() {
    let later = NOW + 7_200_000;
    let next = transition(
        &row(ProviderState::Exhausted),
        &obs(RlStatus::Rejected, Some(later)),
        NOW,
    )
    .unwrap();
    assert_eq!(
        (next.state, next.resets_at_ms, next.source),
        (
            ProviderState::Exhausted,
            Some(later),
            Some(RlSource::RateLimitEvent)
        )
    );
    assert_eq!(next.utilization, Some(0.5));

    let transient = StatusEvent::TransientError {
        class: ProviderErrorClass::Overloaded,
    };
    let backoff = transition(&row(ProviderState::Backoff), &transient, NOW).unwrap();
    assert_eq!(backoff.consecutive_failures, 3);
    assert_eq!(
        backoff.backoff_until_ms,
        Some(NOW + 8_000),
        "2 000 × 2^2 for the third error"
    );
    assert_eq!(
        backoff.last_error_class,
        Some(ProviderErrorClass::Overloaded)
    );

    let ok = transition(&backoff, &StatusEvent::TurnOk, NOW).unwrap();
    assert_eq!(
        (
            ok.state,
            ok.consecutive_failures,
            ok.backoff_until_ms,
            ok.last_error_class
        ),
        (ProviderState::Available, 0, None, None)
    );
}

#[test]
fn backoff_doubles_and_caps() {
    let want = [
        2_000, 4_000, 8_000, 16_000, 32_000, 64_000, 128_000, 256_000, 300_000, 300_000,
    ];
    for (failures, ms) in (0..).zip(want) {
        assert_eq!(backoff_delay_ms(failures), ms, "failures {failures}");
    }
    assert_eq!(backoff_delay_ms(63), BACKOFF_CAP_MS);
    assert_eq!(backoff_delay_ms(u32::MAX), BACKOFF_CAP_MS);
    // the first transient error from a clean row backs off 2 s
    let first = transition(
        &row(ProviderState::Available),
        &StatusEvent::TransientError {
            class: ProviderErrorClass::Transient,
        },
        NOW,
    )
    .unwrap();
    assert_eq!(
        (first.backoff_until_ms, first.consecutive_failures),
        (Some(NOW + 2_000), 1)
    );
}

#[test]
fn unknown_reset_cooldown_doubles_caps_and_resets_after_success() {
    let reject = obs(RlStatus::Rejected, None);
    let mut r =
        ProviderStatusRow::available(claude(), StatusWindow::Window(QuotaWindow::FiveHour), NOW);
    let mut at = NOW;
    // 15 min, 30, 60, 120, 240 (the cap), 240
    for (step, minutes) in (0u32..).zip([15, 30, 60, 120, 240, 240]) {
        r = transition(&r, &reject, at).unwrap();
        assert_eq!(r.state, ProviderState::Exhausted);
        assert_eq!(r.resets_at_ms, Some(at + minutes * 60_000), "step {step}");
        assert_eq!(
            (r.cooldown_step, r.source),
            (step + 1, Some(RlSource::CooldownDefault))
        );
        at = r.resets_at_ms.unwrap() + 1; // next exhaustion after this one expired
    }
    assert_eq!(COOLDOWN.delay_ms(40), COOLDOWN.cap_ms);
    assert_eq!(COOLDOWN.delay_ms(u32::MAX), COOLDOWN.cap_ms);
    // a known reset time leaves the exponent; quota error text uses the same rule
    let known = transition(&r, &obs(RlStatus::Rejected, Some(at + 5)), at).unwrap();
    assert_eq!((known.cooldown_step, known.resets_at_ms), (6, Some(at + 5)));
    let text = StatusEvent::QuotaErrorText {
        window: QuotaWindow::FiveHour,
        resets_at_ms: None,
        cooldown: COOLDOWN,
    };
    let by_text = transition(&r, &text, at).unwrap();
    assert_eq!(
        (by_text.cooldown_step, by_text.resets_at_ms),
        (7, Some(at + 240 * 60_000))
    );
    // a successful turn resets the exponent, and the next unknown reset starts at 15 min again
    let ok = transition(&by_text, &StatusEvent::TurnOk, at + 1).unwrap();
    assert_eq!(
        (ok.state, ok.cooldown_step, ok.resets_at_ms, ok.utilization),
        (ProviderState::Available, 0, None, None)
    );
    let again = transition(&ok, &reject, at + 2).unwrap();
    assert_eq!(again.resets_at_ms, Some(at + 2 + 15 * 60_000));
    // a turn ok that changes nothing writes nothing
    assert_eq!(transition(&ok, &StatusEvent::TurnOk, at + 3), None);
}

#[test]
fn lazy_expiry_reads_available_and_keeps_the_failure_count() {
    let mut ex = row(ProviderState::Exhausted);
    ex.resets_at_ms = Some(NOW);
    assert_eq!(ex.effective_state(NOW - 1), ProviderState::Exhausted);
    assert_eq!(ex.effective_state(NOW), ProviderState::Available);
    let mut bo = row(ProviderState::Backoff);
    bo.backoff_until_ms = Some(NOW);
    assert_eq!(bo.effective_state(NOW), ProviderState::Available);
    // a Backoff row read as Available keeps its failures: the next error continues the exponent
    let next = transition(
        &bo,
        &StatusEvent::TransientError {
            class: ProviderErrorClass::Timeout,
        },
        NOW,
    )
    .unwrap();
    assert_eq!(
        (next.consecutive_failures, next.backoff_until_ms),
        (3, Some(NOW + 8_000))
    );
    // an expired Exhausted row: a new rejection is a real transition from Available
    let reject = transition(&ex, &obs(RlStatus::Rejected, Some(NOW + 5)), NOW).unwrap();
    assert_eq!(reject.resets_at_ms, Some(NOW + 5));
    // the next event writes an expired row back as what it reads as
    let ok = transition(&ex, &StatusEvent::TurnOk, NOW).unwrap();
    assert_eq!(
        (ok.state, ok.resets_at_ms, ok.constraint_violation()),
        (ProviderState::Available, None, None)
    );
    let login = transition(
        &bo,
        &StatusEvent::AuthFailure {
            class: ProviderErrorClass::AuthRequired,
        },
        NOW,
    )
    .unwrap();
    assert_eq!(
        (
            login.state,
            login.backoff_until_ms,
            login.consecutive_failures
        ),
        (ProviderState::AuthRequired, None, 2)
    );
}

#[test]
fn effective_state_is_the_worst_row_and_blocked_until_the_latest() {
    let p = claude();
    let mut a =
        ProviderStatusRow::available(p.clone(), StatusWindow::Window(QuotaWindow::FiveHour), NOW);
    a.state = ProviderState::Exhausted;
    a.resets_at_ms = Some(NOW + 100);
    let mut b =
        ProviderStatusRow::available(p.clone(), StatusWindow::Window(QuotaWindow::SevenDay), NOW);
    b.state = ProviderState::Exhausted;
    b.resets_at_ms = Some(NOW + 900);
    let mut c = ProviderStatusRow::available(p.clone(), StatusWindow::Provider, NOW);
    c.state = ProviderState::Backoff;
    c.backoff_until_ms = Some(NOW + 500);
    let other = ProviderStatusRow {
        state: ProviderState::Disabled,
        ..ProviderStatusRow::available(ProviderId::codex(), StatusWindow::Provider, NOW)
    };
    let rows = [a, b, c, other];
    assert_eq!(effective_state(&rows, &p, NOW), ProviderState::Exhausted);
    assert_eq!(
        blocked_until(&rows, &p, NOW),
        Some(NOW + 900),
        "the max of two Exhausted windows"
    );
    assert_eq!(blocked_until(&rows, &p, NOW + 600), Some(NOW + 900));
    assert_eq!(
        effective_state(&rows, &p, NOW + 900),
        ProviderState::Available
    );
    assert_eq!(blocked_until(&rows, &p, NOW + 900), None);
    assert_eq!(effective_state(&[], &p, NOW), ProviderState::Available);
    assert_eq!(
        effective_state(&rows, &ProviderId::codex(), NOW),
        ProviderState::Disabled
    );
    let ranks: Vec<u8> = ProviderState::ALL.iter().map(|s| s.rank()).collect();
    assert_eq!(ranks, [0, 1, 3, 2, 4, 5, 6]);
}

#[test]
fn utilization_is_active_only_within_its_window() {
    let cap = COOLDOWN.cap_ms;
    let mut w =
        ProviderStatusRow::available(claude(), StatusWindow::Window(QuotaWindow::FiveHour), NOW);
    w.state = ProviderState::Warning;
    w.utilization = Some(0.9);
    w.resets_at_ms = Some(NOW + 10);
    assert_eq!(w.active_utilization(NOW + 9, cap), Some(0.9));
    assert_eq!(
        w.active_utilization(NOW + 10, cap),
        None,
        "a Warning row whose reset passed"
    );
    w.resets_at_ms = None;
    assert_eq!(w.active_utilization(NOW + 1, cap), Some(0.9));
    assert_eq!(
        w.active_utilization(NOW + i64::try_from(cap).unwrap(), cap),
        None
    );
    // an Exhausted row that lazily expired keeps none of its utilization
    let mut ex = w.clone();
    ex.state = ProviderState::Exhausted;
    ex.resets_at_ms = Some(NOW);
    assert_eq!(
        (ex.effective_state(NOW), ex.active_utilization(NOW, cap)),
        (ProviderState::Available, None)
    );
}

#[test]
fn lockdown_rule_keeps_class_and_time() {
    let violation = StatusEvent::GateFailed {
        class: ProviderErrorClass::LockdownViolation,
        canary: false,
    };
    let held = transition(&row(ProviderState::Available), &violation, NOW).unwrap();
    assert_eq!(
        (held.state, held.last_error_class),
        (
            ProviderState::Uncertified,
            Some(ProviderErrorClass::LockdownViolation)
        )
    );
    assert!(is_lockdown_held(&held));
    let t = held.observed_at_ms;
    let later = NOW + 1_000;
    // Events that leave the row (no write) or keep class and time.
    for event in [
        StatusEvent::AuthFailure {
            class: ProviderErrorClass::AuthRequired,
        },
        StatusEvent::GateFailed {
            class: ProviderErrorClass::ConfigDrift,
            canary: false,
        },
        StatusEvent::GateFailed {
            class: ProviderErrorClass::VersionUncertified,
            canary: false,
        },
        StatusEvent::GateFailed {
            class: ProviderErrorClass::AuthRequired,
            canary: true,
        },
        StatusEvent::GateFailed {
            class: ProviderErrorClass::KeyringLocked,
            canary: true,
        },
        StatusEvent::SelfTestPassed { canary: false },
        StatusEvent::LoginOk,
        StatusEvent::TurnOk,
    ] {
        assert_eq!(transition(&held, &event, later), None, "{event:?}");
    }
    let off = transition(&held, &StatusEvent::ConfigOff, later).unwrap();
    assert_eq!(
        (off.state, off.last_error_class, off.observed_at_ms),
        (
            ProviderState::Disabled,
            Some(ProviderErrorClass::LockdownViolation),
            t
        )
    );
    assert_eq!(transition(&off, &violation, later), None, "disabled stays");
    let on = transition(&off, &StatusEvent::ConfigOn, later).unwrap();
    assert_eq!(
        (on.state, on.last_error_class, on.observed_at_ms),
        (
            ProviderState::Uncertified,
            Some(ProviderErrorClass::LockdownViolation),
            t
        )
    );
    // Another violation, and a canary that failed without one, move the time and keep the class.
    for event in [
        violation.clone(),
        StatusEvent::GateFailed {
            class: ProviderErrorClass::Refusal,
            canary: true,
        },
    ] {
        let moved = transition(&on, &event, later).unwrap();
        assert_eq!(
            (moved.state, moved.last_error_class, moved.observed_at_ms),
            (
                ProviderState::Uncertified,
                Some(ProviderErrorClass::LockdownViolation),
                later
            ),
            "{event:?}"
        );
    }
    // Only a passed canary ends it for a CLI provider; a passed Static run does for an API provider.
    let passed = transition(&on, &StatusEvent::SelfTestPassed { canary: true }, later).unwrap();
    assert_eq!(
        (passed.state, passed.last_error_class),
        (ProviderState::Available, None)
    );
    let api = ProviderStatusRow {
        provider_id: ProviderId::api("ollama").unwrap(),
        ..on.clone()
    };
    assert_eq!(
        transition(&api, &StatusEvent::SelfTestPassed { canary: false }, later).map(|r| r.state),
        Some(ProviderState::Available)
    );
    // A row that is not held takes the failure's class.
    let drift = transition(
        &row(ProviderState::Available),
        &StatusEvent::GateFailed {
            class: ProviderErrorClass::ConfigDrift,
            canary: false,
        },
        NOW,
    )
    .unwrap();
    assert!(!is_lockdown_held(&drift));
    let canary_auth = transition(
        &drift,
        &StatusEvent::GateFailed {
            class: ProviderErrorClass::AuthRequired,
            canary: true,
        },
        later,
    )
    .unwrap();
    assert_eq!(
        canary_auth.last_error_class,
        Some(ProviderErrorClass::AuthRequired)
    );
}

#[test]
fn hint_changes_nothing_and_events_target_rows() {
    for state in ProviderState::ALL {
        assert_eq!(
            transition(&row(*state), &obs(RlStatus::Hint, None), NOW),
            None
        );
    }
    assert_eq!(
        obs(RlStatus::Allowed, None).target(),
        EventTarget::Window(QuotaWindow::FiveHour)
    );
    assert_eq!(StatusEvent::TurnOk.target(), EventTarget::AllRows);
    assert_eq!(StatusEvent::LoginOk.target(), EventTarget::Provider);
    let text = StatusEvent::QuotaErrorText {
        window: QuotaWindow::Api,
        resets_at_ms: None,
        cooldown: COOLDOWN,
    };
    assert_eq!(text.target(), EventTarget::Window(QuotaWindow::Api));
}

#[test]
fn quota_window_columns() {
    for (w, text) in [
        (QuotaWindow::FiveHour, "five_hour"),
        (QuotaWindow::SevenDay, "seven_day"),
        (QuotaWindow::Overage, "overage"),
        (QuotaWindow::Api, "api"),
        (QuotaWindow::Unknown, "unknown"),
        (
            QuotaWindow::seven_day_model("overage_included").unwrap(),
            "seven_day_model:overage_included",
        ),
    ] {
        assert_eq!(w.as_column(), text);
        assert_eq!(QuotaWindow::parse_column(text), Ok(w.clone()));
        assert_eq!(
            StatusWindow::parse_column(text),
            Ok(StatusWindow::Window(w))
        );
    }
    assert_eq!(StatusWindow::Provider.to_string(), "provider");
    assert_eq!(
        StatusWindow::parse_column("provider"),
        Ok(StatusWindow::Provider)
    );
    assert_eq!(
        QuotaWindow::parse_column("provider"),
        Err(InvalidQuotaWindow)
    );
    let longest = "a".repeat(64);
    assert!(QuotaWindow::seven_day_model(&longest).is_some());
    for bad in ["", "a b", "x/y", "é", &"a".repeat(65)] {
        assert_eq!(QuotaWindow::seven_day_model(bad), None, "{bad:?}");
        assert!(QuotaWindow::parse_column(&format!("seven_day_model:{bad}")).is_err());
    }
    assert!(QuotaWindow::parse_column("ten_hour").is_err());
    assert_eq!(
        ProviderState::NAMES,
        [
            "available",
            "warning",
            "exhausted",
            "backoff",
            "auth_required",
            "uncertified",
            "disabled"
        ]
    );
    assert_eq!(
        RlSource::NAMES,
        [
            "rate_limit_event",
            "error_text",
            "usage_command",
            "http_headers",
            "cooldown_default"
        ]
    );
}

#[test]
fn status_row_constraints() {
    let mut r = ProviderStatusRow::available(claude(), StatusWindow::Provider, NOW);
    assert_eq!(r.constraint_violation(), None);
    for bad in [1.5, -0.1, f64::NAN, f64::INFINITY] {
        r.utilization = Some(bad);
        assert!(r.constraint_violation().is_some(), "{bad}");
    }
    r.utilization = Some(1.0);
    assert_eq!(r.constraint_violation(), None);
    r.state = ProviderState::Exhausted;
    assert!(r.constraint_violation().is_some());
    r.state = ProviderState::Backoff;
    assert!(r.constraint_violation().is_some());
    // spec 13's quota_window pattern, for a label built without QuotaWindow::seven_day_model
    let window = |label: &str| {
        ProviderStatusRow::available(
            claude(),
            StatusWindow::Window(QuotaWindow::SevenDayModel(label.into())),
            NOW,
        )
    };
    for good in ["overage_included", "a", "A.b-c_9", &"x".repeat(64)] {
        assert_eq!(window(good).constraint_violation(), None, "{good}");
    }
    for bad in ["", "a b", "é", "a/b", &"x".repeat(65)] {
        let violation = window(bad).constraint_violation();
        assert!(
            violation.is_some_and(|v| v.starts_with("quota_window")),
            "{bad}"
        );
    }
}
