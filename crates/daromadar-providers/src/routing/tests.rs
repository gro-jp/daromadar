//! Spec 05 Tests "routing.toml" (from M2, claude-only file): the template parses with its values, each
//! validation rule of §11 has a failing case, the three interim errors name their milestones, removed names
//! name their replacement, and no error ever quotes a value.

use super::*;

const BASE: &str = "version = 1\n[roles.general]\nchain = [\"claude\"]\n[providers.claude]\nkind = \"claude_cli\"\n";

fn errors(text: &str) -> Vec<RoutingError> {
    match RoutingConfig::parse(text) {
        Ok(cfg) => panic!("expected an error, parsed {cfg:?}"),
        Err(e) => {
            assert!(!e.0.is_empty());
            e.0
        }
    }
}

/// The one error of `text`.
fn one(text: &str) -> RoutingError {
    let errs = errors(text);
    assert_eq!(errs.len(), 1, "{text}\n{errs:#?}");
    errs.into_iter().next().unwrap()
}

/// `BASE` with `line` added to `[providers.claude]`.
fn claude_with(line: &str) -> String {
    format!("{BASE}{line}\n")
}

/// `BASE` with `line` added to `[roles.general]`.
fn role_with(line: &str) -> String {
    BASE.replace(
        "chain = [\"claude\"]\n",
        &format!("chain = [\"claude\"]\n{line}\n"),
    )
}

/// `BASE` with a `[defaults]` table holding `line`.
fn defaults_with(line: &str) -> String {
    format!("{BASE}[defaults]\n{line}\n")
}

/// A whole document: `top` before the role, `role` in `[roles.general]`, `claude` in
/// `[providers.claude]`, `tail` after it.
fn doc(top: &str, role: &str, claude: &str, tail: &str) -> String {
    format!(
        "version = 1\n{top}\n[roles.general]\nchain = [\"claude\"]\n{role}\n[providers.claude]\n\
         kind = \"claude_cli\"\n{claude}\n{tail}\n"
    )
}

#[test]
fn template_parses_with_the_m2_values() {
    let cfg = RoutingConfig::template().unwrap();
    assert_eq!(cfg.version, 1);
    assert_eq!(cfg.defaults, Defaults::default());
    assert_eq!(cfg.sessions, Sessions::default());
    assert_eq!(cfg.tribunal, None);
    assert_eq!(cfg.roles.len(), 1);
    assert_eq!(cfg.roles["general"].chain, vec![ProviderId::claude()]);
    assert!(cfg.roles["general"].models.is_empty() && cfg.roles["general"].effort.is_empty());
    assert_eq!(cfg.providers.len(), 1);
    let claude = &cfg.providers[&ProviderId::claude()];
    assert_eq!(
        claude,
        &ProviderConfig {
            kind: ProviderKind::ClaudeCli,
            enabled: true,
            auth: AuthMode::Subscription,
            allow_unattended: false,
            reserve_utilization: 0.8,
            interactive_ceiling: 1.0,
            allow_overage: false,
            max_concurrent_turns: 1,
            resume: None,
            binary: String::new(),
            on_version_change: OnVersionChange::SelfTest,
            models: ProviderModels {
                default: "claude-sonnet-5-5".into()
            },
            effort: None,
        }
    );
    // Decision 85: the canary and every turn run on Sonnet 5.5 unless the owner changes the template.
    assert_eq!(claude.default_model(), Some("claude-sonnet-5-5"));
    // A minimal file takes every default of §11 and decision 20.
    let minimal = RoutingConfig::parse(BASE).unwrap();
    assert_eq!(minimal.defaults, cfg.defaults);
    assert_eq!(minimal.sessions, cfg.sessions);
    let m = &minimal.providers[&ProviderId::claude()];
    assert_eq!(
        m.default_model(),
        None,
        "no models table: the vendor default"
    );
    assert_eq!(
        ProviderConfig {
            models: claude.models.clone(),
            ..m.clone()
        },
        *claude
    );
}

#[test]
fn claude_resume_defaults_false_until_m2b() {
    let claude = ProviderId::claude();
    // The template has `sessions.resume = true` and no `resume` key for claude: condition 0 is false, so
    // the verdict is `Replay` and the turn replays (§4.11).
    let cfg = RoutingConfig::template().unwrap();
    assert!(cfg.sessions.resume);
    assert_eq!(cfg.providers[&claude].resume, None);
    assert!(!cfg.providers[&claude].resume_enabled());
    assert!(!cfg.resume_enabled(&claude));
    // `resume = false` says the same; a provider the file does not define never resumes.
    let explicit = RoutingConfig::parse(&claude_with("resume = false")).unwrap();
    assert_eq!(explicit.providers[&claude].resume, Some(false));
    assert!(!explicit.resume_enabled(&claude));
    assert!(!cfg.resume_enabled(&ProviderId::codex()));
    // The master switch alone turns it off as well.
    let off = RoutingConfig::parse(&format!("{BASE}[sessions]\nresume = false\n")).unwrap();
    assert!(!off.sessions.resume && !off.resume_enabled(&claude));
    // The rule itself: a CLI provider with `resume = true` and the master switch on resumes (M2b and the
    // codex and agy probes lift the refusals); an API kind never does.
    let mut on = cfg.clone();
    on.providers.get_mut(&claude).unwrap().resume = Some(true);
    assert!(on.resume_enabled(&claude));
    on.sessions.resume = false;
    assert!(!on.resume_enabled(&claude));
    let api = ProviderConfig {
        kind: ProviderKind::AnthropicMessages,
        resume: Some(true),
        ..cfg.providers[&claude].clone()
    };
    assert!(!api.resume_enabled());
}

#[test]
fn claude_resume_true_refused_until_m2b() {
    let e = one(&claude_with("resume = true"));
    assert_eq!(e.key, "providers.claude.resume");
    assert!(
        matches!(
            e.kind,
            RoutingErrorKind::NotUntil {
                milestone: "M2b",
                ..
            }
        ),
        "{e:?}"
    );
    assert_eq!(
        e.at,
        Some(Position {
            line: 6,
            column: 10
        })
    );
    let text = e.to_string();
    assert!(
        text.starts_with("providers.claude.resume at line 6 column 10: not supported until M2b"),
        "{text}"
    );
}

#[test]
fn other_providers_and_kinds_name_m6_until_m6_router() {
    // Another CLI provider, even one breaking codex's own rules: one error at its table, and the role
    // naming it adds none.
    let codex = "version = 1\n[roles.general]\nchain = [\"claude\", \"codex\"]\nmodels = { codex = \"x\" }\n\
                 [providers.claude]\nkind = \"claude_cli\"\n[providers.codex]\nkind = \"codex_cli\"\n\
                 max_concurrent_turns = 2\nquota_probe = \"app_server\"\nauth = \"api_key\"\n";
    let e = one(codex);
    assert_eq!(e.key, "providers.codex");
    assert!(matches!(
        e.kind,
        RoutingErrorKind::NotUntil {
            milestone: "M6",
            ..
        }
    ));
    // The same chain without the codex table: the chain entry itself names M6, not the generic "does not
    // define" rule, so the owner is not sent to add a table that fails in turn. A reviewer likewise.
    let e = one(&BASE.replace("[\"claude\"]", "[\"claude\", \"codex\"]"));
    assert_eq!(e.key, "roles.general.chain");
    assert!(
        matches!(
            e.kind,
            RoutingErrorKind::NotUntil {
                milestone: "M6",
                ..
            }
        ),
        "{e:?}"
    );
    assert_eq!(e.at.map(|p| p.line), Some(3), "{e:?}");
    let e = one(&format!(
        "{BASE}[tribunal]\nreviewers = [\"claude\", \"api:x\"]\nquorum = 1\n"
    ));
    assert_eq!(e.key, "tribunal.reviewers");
    assert!(e.to_string().contains("until M6"), "{e}");
    // An API provider, with its id quoted in the key path.
    let api = format!(
        "{BASE}[providers.\"api:ollama\"]\nkind = \"openai_chat\"\nauth = \"none\"\n\
         base_url = \"http://127.0.0.1:11434/v1\"\n"
    );
    let e = one(&api);
    assert_eq!(e.key, "providers.\"api:ollama\"");
    assert!(e.to_string().contains("until M6"), "{e}");
    // claude with another kind.
    for kind in ["codex_cli", "anthropic_messages"] {
        let e = one(&BASE.replace("claude_cli", kind));
        assert_eq!(e.key, "providers.claude.kind");
        assert!(
            matches!(
                e.kind,
                RoutingErrorKind::NotUntil {
                    milestone: "M6",
                    ..
                }
            ),
            "{kind}"
        );
    }
    // A kind that does not exist at all is a value error, not an interim one.
    let e = one(&BASE.replace("claude_cli", "gemini_cli"));
    assert!(matches!(e.kind, RoutingErrorKind::InvalidValue { .. }));
}

#[test]
fn oauth_token_refused_until_m4() {
    let e = one(&claude_with("auth = \"oauth_token\""));
    assert_eq!(e.key, "providers.claude.auth");
    assert!(matches!(
        e.kind,
        RoutingErrorKind::NotUntil {
            milestone: "M4",
            ..
        }
    ));
    assert!(e.to_string().contains("until M4"));
    // The two auth modes claude has at M2 load.
    for (auth, mode) in [
        ("subscription", AuthMode::Subscription),
        ("api_key", AuthMode::ApiKey),
    ] {
        let cfg = RoutingConfig::parse(&claude_with(&format!("auth = \"{auth}\""))).unwrap();
        assert_eq!(cfg.providers[&ProviderId::claude()].auth, mode);
    }
}

/// Each rule of §11 that applies to the claude-only file, with one failing case: the key the error names
/// and a check of its kind.
#[test]
fn each_validation_rule_has_a_failing_case() {
    type Check = fn(&RoutingErrorKind) -> bool;
    let rule: Check = |k| matches!(k, RoutingErrorKind::Rule { .. });
    let invalid: Check = |k| matches!(k, RoutingErrorKind::InvalidValue { .. });
    let wrong: Check = |k| matches!(k, RoutingErrorKind::WrongType { .. });
    let missing: Check = |k| *k == RoutingErrorKind::MissingKey;
    let unknown: Check = |k| *k == RoutingErrorKind::UnknownKey;
    let m6: Check = |k| {
        matches!(
            k,
            RoutingErrorKind::NotUntil {
                milestone: "M6",
                ..
            }
        )
    };
    let tribunal = |body: &str| format!("{BASE}[tribunal]\n{body}\n");
    let no_claude_table = "version = 1\n[roles.general]\nchain = [\"claude\"]\n";
    let cases: Vec<(String, &str, Check)> = vec![
        // version == 1
        (BASE.replace("version = 1\n", ""), "version", missing),
        (BASE.replace("version = 1", "version = 2"), "version", rule),
        (
            BASE.replace("version = 1", "version = \"1\""),
            "version",
            wrong,
        ),
        (
            BASE.replace("version = 1", "version = -1"),
            "version",
            invalid,
        ),
        // every chain entry names a defined provider (until M6 another id names M6 instead)
        (no_claude_table.into(), "roles.general.chain", rule),
        (
            BASE.replace("[\"claude\"]", "[\"claude\", \"api:x\"]"),
            "roles.general.chain",
            m6,
        ),
        (
            BASE.replace("[\"claude\"]", "[\"claude\", 5]"),
            "roles.general.chain",
            wrong,
        ),
        (
            BASE.replace("[\"claude\"]", "\"claude\""),
            "roles.general.chain",
            wrong,
        ),
        (
            BASE.replace("chain = [\"claude\"]\n", ""),
            "roles.general.chain",
            missing,
        ),
        // defaults.role exists; at least one role
        (defaults_with("role = \"planning\""), "defaults.role", rule),
        (defaults_with("role = 1"), "defaults.role", wrong),
        (
            "version = 1\n[providers.claude]\nkind = \"claude_cli\"\n".into(),
            "roles",
            rule,
        ),
        (
            "version = 1\nroles = 5\n[providers.claude]\nkind = \"claude_cli\"\n".into(),
            "roles",
            wrong,
        ),
        (
            "version = 1\n[roles]\ngeneral = 1\n[providers.claude]\nkind = \"claude_cli\"\n".into(),
            "roles.general",
            wrong,
        ),
        (
            "version = 1\nproviders = 1\n[roles.general]\nchain = [\"claude\"]\n".into(),
            "providers",
            wrong,
        ),
        (
            "version = 1\n[roles.general]\nchain = []\n[providers]\nclaude = 1\n".into(),
            "providers.claude",
            wrong,
        ),
        // kind
        (
            BASE.replace("kind = \"claude_cli\"", "enabled = true"),
            "providers.claude.kind",
            missing,
        ),
        (
            BASE.replace("kind = \"claude_cli\"", "kind = 3"),
            "providers.claude.kind",
            wrong,
        ),
        // auth
        (
            claude_with("auth = \"none\""),
            "providers.claude.auth",
            rule,
        ),
        (
            claude_with("auth = \"password\""),
            "providers.claude.auth",
            invalid,
        ),
        // reserve and ceiling in [0, 1], reserve ≤ ceiling
        (
            claude_with("reserve_utilization = 1.5"),
            "providers.claude.reserve_utilization",
            invalid,
        ),
        (
            claude_with("reserve_utilization = -0.1"),
            "providers.claude.reserve_utilization",
            invalid,
        ),
        (
            claude_with("reserve_utilization = nan"),
            "providers.claude.reserve_utilization",
            invalid,
        ),
        (
            claude_with("reserve_utilization = 2"),
            "providers.claude.reserve_utilization",
            invalid,
        ),
        (
            claude_with("interactive_ceiling = \"1\""),
            "providers.claude.interactive_ceiling",
            wrong,
        ),
        (
            claude_with("reserve_utilization = 0.9\ninteractive_ceiling = 0.5"),
            "providers.claude.reserve_utilization",
            rule,
        ),
        (
            claude_with("interactive_ceiling = 0.5"),
            "providers.claude.interactive_ceiling",
            rule,
        ),
        // max_concurrent_turns ≥ 1
        (
            claude_with("max_concurrent_turns = 0"),
            "providers.claude.max_concurrent_turns",
            invalid,
        ),
        (
            claude_with("max_concurrent_turns = 1.5"),
            "providers.claude.max_concurrent_turns",
            wrong,
        ),
        // types and enums of the other claude keys
        (
            claude_with("enabled = \"yes\""),
            "providers.claude.enabled",
            wrong,
        ),
        (claude_with("resume = 1"), "providers.claude.resume", wrong),
        (
            claude_with("binary = false"),
            "providers.claude.binary",
            wrong,
        ),
        (
            claude_with("on_version_change = \"ignore\""),
            "providers.claude.on_version_change",
            invalid,
        ),
        (
            claude_with("on_version_change = 1"),
            "providers.claude.on_version_change",
            wrong,
        ),
        (
            claude_with("effort = \"huge\""),
            "providers.claude.effort",
            invalid,
        ),
        (claude_with("effort = 2"), "providers.claude.effort", wrong),
        (
            claude_with("models = \"opus\""),
            "providers.claude.models",
            wrong,
        ),
        (
            claude_with("models = { default = 1 }"),
            "providers.claude.models.default",
            wrong,
        ),
        (
            claude_with("models = { opus = \"x\" }"),
            "providers.claude.models.opus",
            unknown,
        ),
        // every duration parses under the value rule and is > 0
        (
            defaults_with("turn_timeout = \"0s\""),
            "defaults.turn_timeout",
            invalid,
        ),
        (
            defaults_with("turn_timeout = \"0\""),
            "defaults.turn_timeout",
            invalid,
        ),
        (
            defaults_with("turn_timeout = \"30\""),
            "defaults.turn_timeout",
            invalid,
        ),
        (
            defaults_with("turn_timeout = \"30 min\""),
            "defaults.turn_timeout",
            invalid,
        ),
        (
            defaults_with("turn_timeout = \"1.5h\""),
            "defaults.turn_timeout",
            invalid,
        ),
        (
            defaults_with("turn_timeout = 1800"),
            "defaults.turn_timeout",
            wrong,
        ),
        (
            format!("{BASE}[sessions]\nresume_max_idle = \"\"\n"),
            "sessions.resume_max_idle",
            invalid,
        ),
        // startup_timeout ≤ idle_timeout ≤ turn_timeout
        (
            defaults_with("startup_timeout = \"6m\""),
            "defaults.startup_timeout",
            rule,
        ),
        (
            defaults_with("idle_timeout = \"31m\""),
            "defaults.idle_timeout",
            rule,
        ),
        (
            defaults_with("turn_timeout = \"4m\""),
            "defaults.turn_timeout",
            rule,
        ),
        // the other [defaults] and [sessions] keys
        (defaults_with("sticky = 1"), "defaults.sticky", wrong),
        (
            defaults_with("max_transient_retries = -1"),
            "defaults.max_transient_retries",
            invalid,
        ),
        (
            defaults_with("on_all_exhausted = \"wait\""),
            "defaults.on_all_exhausted",
            invalid,
        ),
        (
            format!("{BASE}[sessions]\nresume = \"yes\"\n"),
            "sessions.resume",
            wrong,
        ),
        (
            "version = 1\ndefaults = 1\n[roles.planning]\nchain = []\n".into(),
            "defaults",
            wrong,
        ),
        // models and effort keys in roles name providers in that role's chain; effort values in the enum
        (
            role_with("models = { codex = \"x\" }"),
            "roles.general.models.codex",
            rule,
        ),
        (
            role_with("effort = { claude = \"huge\" }"),
            "roles.general.effort.claude",
            invalid,
        ),
        (
            role_with("effort = { claude = \"\" }"),
            "roles.general.effort.claude",
            invalid,
        ),
        (
            role_with("models = { claude = 1 }"),
            "roles.general.models.claude",
            wrong,
        ),
        (role_with("models = 1"), "roles.general.models", wrong),
        // tribunal.quorum in 1..=len(reviewers), every reviewer a defined provider
        (
            tribunal("reviewers = [\"claude\"]\nquorum = 2"),
            "tribunal.quorum",
            rule,
        ),
        (
            tribunal("reviewers = [\"claude\"]\nquorum = 0"),
            "tribunal.quorum",
            rule,
        ),
        (
            "version = 1\n[roles.general]\nchain = []\n[tribunal]\nreviewers = [\"claude\"]\nquorum = 1\n"
                .into(),
            "tribunal.reviewers",
            rule,
        ),
        (
            tribunal("reviewers = [\"claude\", \"agy\"]\nquorum = 1"),
            "tribunal.reviewers",
            m6,
        ),
        (
            tribunal("reviewers = [\"claude\"]"),
            "tribunal.quorum",
            missing,
        ),
        (tribunal("quorum = 1"), "tribunal.reviewers", missing),
        (
            tribunal("reviewers = [\"claude\"]\nquorum = 1\ntimeout = \"0s\""),
            "tribunal.timeout",
            invalid,
        ),
        (
            "version = 1\ntribunal = []\n[roles.general]\nchain = []\n".into(),
            "tribunal",
            wrong,
        ),
    ];
    for (text, key, check) in cases {
        let e = one(&text);
        assert_eq!(e.key, key, "{text}");
        assert!(check(&e.kind), "{text}: {e:?}");
    }
}

#[test]
fn unit_strings_parse_equal_and_every_key_loads() {
    let a = RoutingConfig::parse(&defaults_with("turn_timeout = \"30m\"")).unwrap();
    let b = RoutingConfig::parse(&defaults_with("turn_timeout = \"1800s\"")).unwrap();
    assert_eq!(a.defaults.turn_timeout, b.defaults.turn_timeout);
    assert_eq!(a.defaults.turn_timeout.as_ms(), 1_800_000);
    // Every key of the claude-only file with a non-default value.
    let text = "version = 1\n\
        [defaults]\nrole = \"planning\"\nsticky = false\nmax_transient_retries = 0\n\
        on_all_exhausted = \"fail\"\nunknown_reset_cooldown = \"1m\"\nmax_unknown_reset_cooldown = \"2h\"\n\
        turn_timeout = \"1h\"\nidle_timeout = \"10m\"\nstartup_timeout = \"20s\"\npause_grace = \"1m\"\n\
        interrupt_grace = \"3s\"\nkill_grace = \"2s\"\nslot_wait = \"1m\"\n\
        [sessions]\nresume = false\nresume_max_idle = \"30m\"\n\
        [roles.planning]\nchain = [\"claude\"]\nmodels = { claude = \"opus\" }\neffort = { claude = \"high\" }\n\
        [roles.empty]\nchain = []\n\
        [providers.claude]\nkind = \"claude_cli\"\nenabled = false\nauth = \"api_key\"\nallow_unattended = true\n\
        reserve_utilization = 0\ninteractive_ceiling = 1\nallow_overage = true\nmax_concurrent_turns = 2\n\
        binary = \"/opt/claude\"\non_version_change = \"disable\"\nmodels = { default = \"\" }\neffort = \"max\"\n\
        [tribunal]\nreviewers = [\"claude\"]\nquorum = 1\n";
    let cfg = RoutingConfig::parse(text).unwrap();
    let d = &cfg.defaults;
    assert_eq!(d.role, "planning");
    assert!(!d.sticky);
    assert_eq!(d.max_transient_retries, 0);
    assert_eq!(d.on_all_exhausted, OnAllExhausted::Fail);
    assert_eq!(
        d.cooldown(),
        CooldownPolicy {
            base_ms: 60_000,
            cap_ms: 7_200_000
        }
    );
    assert_eq!(
        [
            d.turn_timeout,
            d.idle_timeout,
            d.startup_timeout,
            d.pause_grace,
            d.interrupt_grace,
            d.kill_grace,
            d.slot_wait
        ]
        .map(DurationMs::as_ms),
        [3_600_000, 600_000, 20_000, 60_000, 3_000, 2_000, 60_000]
    );
    assert!(!cfg.sessions.resume);
    assert_eq!(cfg.sessions.resume_max_idle.as_ms(), 1_800_000);
    let planning = &cfg.roles["planning"];
    assert_eq!(planning.models[&ProviderId::claude()], "opus");
    assert_eq!(planning.effort[&ProviderId::claude()], Effort::High);
    assert!(cfg.roles["empty"].chain.is_empty());
    let c = &cfg.providers[&ProviderId::claude()];
    assert!(!c.enabled && c.allow_unattended && c.allow_overage);
    assert_eq!((c.reserve_utilization, c.interactive_ceiling), (0.0, 1.0));
    assert_eq!(c.max_concurrent_turns, 2);
    assert_eq!(c.binary, "/opt/claude");
    assert_eq!(c.on_version_change, OnVersionChange::Disable);
    assert_eq!(c.default_model(), None);
    assert_eq!(c.effort, Some(Effort::Max));
    assert_eq!(
        cfg.tribunal,
        Some(Tribunal {
            reviewers: vec![ProviderId::claude()],
            quorum: 1,
            timeout: DurationMs::from_ms(120_000)
        })
    );
    // The default cooldown policy of §10.3.
    assert_eq!(
        Defaults::default().cooldown(),
        CooldownPolicy {
            base_ms: 900_000,
            cap_ms: 14_400_000
        }
    );
}

#[test]
fn unknown_keys_and_keys_of_other_kinds_are_rejected() {
    let e = one(&claude_with("colour = \"blue\""));
    assert_eq!(e.key, "providers.claude.colour");
    assert_eq!(e.kind, RoutingErrorKind::UnknownKey);
    assert_eq!(
        e.to_string(),
        "providers.claude.colour at line 6 column 1: unknown key"
    );
    for (text, key) in [
        (format!("x = 1\n{BASE}"), "x"),
        (format!("{BASE}[schedules]\na = 1\n"), "schedules"),
        (defaults_with("role_x = \"a\""), "defaults.role_x"),
        (
            format!("{BASE}[sessions]\nresume_age = \"1h\"\n"),
            "sessions.resume_age",
        ),
        (role_with("sticky = true"), "roles.general.sticky"),
        (
            format!("{BASE}[tribunal]\nreviewers = [\"claude\"]\nquorum = 1\nenabled = true\n"),
            "tribunal.enabled",
        ),
    ] {
        let e = one(&text);
        assert_eq!(
            (e.key.as_str(), &e.kind),
            (key, &RoutingErrorKind::UnknownKey),
            "{text}"
        );
    }
    for key in [
        "api_key_handle = \"vault://providers/k\"",
        "quota_probe = \"none\"",
        "usage_poll_max_age = \"10m\"",
        "base_url = \"https://api.anthropic.com\"",
        "flavor = \"openai\"",
        "max_output_tokens = 8192",
        "max_model_requests = 25",
        "prompt_caching = true",
        "price = { input = 0.0 }",
    ] {
        let e = one(&claude_with(key));
        assert_eq!(
            e.kind,
            RoutingErrorKind::KeyNotForKind {
                kind: ProviderKind::ClaudeCli
            },
            "{key}"
        );
        assert!(e.to_string().ends_with("not allowed for kind claude_cli"));
    }
}

#[test]
fn removed_names_name_their_replacement() {
    let cases = [
        (
            claude_with("mcp_tool_timeout_ms = 600000"),
            "mcp.client_timeout",
        ),
        (
            defaults_with("mcp_tool_timeout_ms = 600000"),
            "mcp.client_timeout",
        ),
        (
            defaults_with("resume_max_age_ms = 1"),
            "sessions.resume_max_idle",
        ),
        (
            format!("{BASE}[sessions]\nresume_max_idle_ms = 1\n"),
            "sessions.resume_max_idle",
        ),
        (
            defaults_with("resume_vendor_sessions = true"),
            "sessions.resume",
        ),
        (
            defaults_with("turn_timeout_ms = 1"),
            "defaults.turn_timeout",
        ),
        (
            defaults_with("idle_timeout_ms = 1"),
            "defaults.idle_timeout",
        ),
        (defaults_with("pause_grace_ms = 1"), "defaults.pause_grace"),
        (
            defaults_with("interrupt_grace_ms = 1"),
            "defaults.interrupt_grace",
        ),
        (defaults_with("kill_grace_ms = 1"), "defaults.kill_grace"),
        (defaults_with("slot_wait_ms = 1"), "defaults.slot_wait"),
        (
            defaults_with("unknown_reset_cooldown_ms = 1"),
            "defaults.unknown_reset_cooldown",
        ),
        (
            defaults_with("max_unknown_reset_cooldown_ms = 1"),
            "defaults.max_unknown_reset_cooldown",
        ),
        (
            claude_with("usage_poll_max_age_ms = 1"),
            "usage_poll_max_age",
        ),
        (
            format!(
                "{BASE}[tribunal]\nreviewers = [\"claude\"]\nquorum = 1\ntimeout_ms = 120000\n"
            ),
            "tribunal.timeout",
        ),
    ];
    for (text, replacement) in cases {
        let e = one(&text);
        let RoutingErrorKind::RemovedKey { replacement: r } = e.kind else {
            panic!("{text}: {e:?}");
        };
        assert!(r.starts_with(replacement), "{text}: {r}");
        assert!(
            e.to_string()
                .contains(&format!("removed key; use {replacement}"))
        );
    }
    // `timeout_ms` is a removed name only in `[tribunal]`.
    assert_eq!(
        one(&defaults_with("timeout_ms = 1")).kind,
        RoutingErrorKind::UnknownKey
    );
}

#[test]
fn provider_ids_outside_the_spec_13_pattern_are_rejected() {
    for (id, path) in [
        ("api:Foo", "providers.\"api:Foo\""),
        ("api:", "providers.\"api:\""),
        ("Claude", "providers.Claude"),
        ("api:a b", "providers.\"api:a b\""),
    ] {
        let e = one(&format!(
            "{BASE}[providers.\"{id}\"]\nkind = \"openai_chat\"\n"
        ));
        assert_eq!(e.key, path);
        assert!(
            matches!(e.kind, RoutingErrorKind::InvalidValue { .. }),
            "{id}"
        );
        assert!(e.to_string().contains("expected a provider id"));
        // In a chain the id itself is the problem; nothing cascades.
        let e = one(&BASE.replace("[\"claude\"]", &format!("[\"claude\", \"{id}\"]")));
        assert_eq!(e.key, "roles.general.chain");
        assert!(matches!(e.kind, RoutingErrorKind::InvalidValue { .. }));
    }
    let e = one(&role_with("models = { \"api:Foo\" = \"x\" }"));
    assert_eq!(e.key, "roles.general.models.\"api:Foo\"");
}

#[test]
fn syntax_errors_carry_a_position() {
    let e = one("version = 1\n[roles\n");
    assert_eq!(e.key, "");
    assert!(matches!(e.kind, RoutingErrorKind::Syntax { .. }));
    assert_eq!(e.at.unwrap().line, 2);
    assert!(e.to_string().starts_with("line 2 column "), "{e}");
    // A duplicate key is a syntax error too.
    let e = one(&claude_with("enabled = true\nenabled = false"));
    assert!(matches!(e.kind, RoutingErrorKind::Syntax { .. }));
    assert_eq!(e.at.unwrap().line, 7);
}

/// Spec 10 §9.2, spec 00 §11.3: a value pasted into the wrong key may be a secret, so no error text
/// quotes the value it rejected, and a syntax error does not quote the source line.
#[test]
fn errors_never_quote_the_rejected_value() {
    const SECRET: &str = "sk-ant-oat01-SECRETVALUE";
    let docs = [
        BASE.replace("version = 1", "version = \"{s}\""),
        doc("[defaults]\nturn_timeout = \"{s}\"", "", "", ""),
        doc("[defaults]\nsticky = \"{s}\"", "", "", ""),
        doc("[defaults]\non_all_exhausted = \"{s}\"", "", "", ""),
        doc("[defaults]\nmax_transient_retries = \"{s}\"", "", "", ""),
        doc("[sessions]\nresume = \"{s}\"", "", "", ""),
        doc("", "effort = { claude = \"{s}\" }", "", ""),
        doc(
            "",
            "models = { claude = 5 }",
            "",
            "[roles.other]\nchain = [\"{s}\"]",
        ),
        doc("", "", "auth = \"{s}\"", ""),
        doc("", "", "effort = \"{s}\"", ""),
        doc("", "", "reserve_utilization = \"{s}\"", ""),
        doc("", "", "resume = \"{s}\"", ""),
        doc("", "", "enabled = \"{s}\"", ""),
        doc("", "", "max_concurrent_turns = \"{s}\"", ""),
        doc("", "", "on_version_change = \"{s}\"", ""),
        doc("", "", "models = \"{s}\"", ""),
        BASE.replace("claude_cli", "{s}"),
        doc(
            "",
            "",
            "",
            "[tribunal]\nreviewers = [\"{s}\"]\nquorum = \"{s}\"\ntimeout = \"{s}\"",
        ),
        doc("", "", "binary = \"{s}", ""),
        doc("", "", "binary = '''{s}", ""),
        doc("", "", "binary = {s}", ""),
    ];
    for text in docs {
        let text = text.replace("{s}", SECRET);
        let errs = match RoutingConfig::parse(&text) {
            Err(e) => e,
            Ok(cfg) => panic!("{text}\n{cfg:?}"),
        };
        let shown = format!("{errs} {errs:?}");
        assert!(!shown.contains("SECRETVALUE"), "{text}\n{shown}");
    }
}

#[test]
fn every_problem_is_reported_in_file_order() {
    let text = "version = 2\n[defaults]\nturn_timeout = \"30\"\n[roles.general]\nchain = [\"claude\"]\n\
                [providers.claude]\nkind = \"claude_cli\"\nresume = true\nauth = \"oauth_token\"\nbogus = 1\n";
    let errs = errors(text);
    let keys: Vec<&str> = errs.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "version",
            "defaults.turn_timeout",
            "providers.claude.resume",
            "providers.claude.auth",
            "providers.claude.bogus"
        ]
    );
    let shown = RoutingErrors(errs).to_string();
    assert_eq!(shown.lines().count(), 5);
    assert!(
        shown.lines().all(|l| l.starts_with("routing.toml: ")),
        "{shown}"
    );
    assert!(
        shown.starts_with("routing.toml: version at line 1 column 11: must be 1"),
        "{shown}"
    );
}

#[test]
fn snapshot_has_the_file_keys_with_defaults_applied() {
    let cfg = RoutingConfig::template().unwrap();
    let claude = ProviderId::claude();
    assert_eq!(
        cfg.providers[&claude].snapshot(),
        serde_json::json!({
            "kind": "claude_cli",
            "enabled": true,
            "auth": "subscription",
            "allow_unattended": false,
            "reserve_utilization": 0.8,
            "interactive_ceiling": 1.0,
            "allow_overage": false,
            "max_concurrent_turns": 1,
            "binary": "",
            "on_version_change": "self_test",
            "models": { "default": "claude-sonnet-5-5" },
            "effort": "",
        })
    );
    let with = RoutingConfig::parse(&claude_with("resume = false\neffort = \"low\"")).unwrap();
    let snapshot = with.providers[&claude].snapshot();
    assert_eq!(snapshot["resume"], false);
    assert_eq!(snapshot["effort"], "low");
    // The profile row's digest over it is the same for the same table.
    assert_eq!(
        crate::state::config_digest(&claude, &snapshot),
        crate::state::config_digest(&claude, &with.providers[&claude].snapshot())
    );
}

#[test]
fn positions_count_lines_and_characters_from_one() {
    let text = "ab\nçd = 1\n";
    assert_eq!(Position::at(text, 0), Position { line: 1, column: 1 });
    assert_eq!(Position::at(text, 3), Position { line: 2, column: 1 });
    // `ç` is two bytes: the byte after it is the second character of the line.
    assert_eq!(Position::at(text, 5), Position { line: 2, column: 2 });
    // An offset inside a character counts from the character's start; one past the end is clamped.
    assert_eq!(Position::at(text, 4), Position { line: 2, column: 1 });
    assert_eq!(Position::at(text, 99), Position { line: 3, column: 1 });
}

#[test]
fn error_texts_and_kind() {
    let kinds = [
        (
            RoutingErrorKind::Syntax {
                detail: "invalid key".into(),
            },
            "invalid TOML: invalid key",
        ),
        (RoutingErrorKind::UnknownKey, "unknown key"),
        (
            RoutingErrorKind::RemovedKey {
                replacement: "sessions.resume",
            },
            "removed key; use sessions.resume",
        ),
        (
            RoutingErrorKind::KeyNotForKind {
                kind: ProviderKind::ClaudeCli,
            },
            "not allowed for kind claude_cli",
        ),
        (RoutingErrorKind::MissingKey, "missing key"),
        (
            RoutingErrorKind::WrongType {
                expected: "a table",
            },
            "expected a table",
        ),
        (
            RoutingErrorKind::InvalidValue { expected: "fail" },
            "invalid value; expected fail",
        ),
        (RoutingErrorKind::Rule { rule: "must be 1" }, "must be 1"),
        (
            RoutingErrorKind::NotUntil {
                milestone: "M6",
                detail: "codex",
            },
            "not supported until M6: codex",
        ),
    ];
    for (kind, text) in kinds {
        assert_eq!(kind.to_string(), text);
    }
    let missing = RoutingError {
        key: "version".into(),
        at: None,
        kind: RoutingErrorKind::MissingKey,
    };
    assert_eq!(missing.to_string(), "version: missing key");
    let errs = RoutingErrors(vec![missing]);
    assert_eq!(errs.kind(), ErrorKind::InvalidInput);
    let e: &dyn std::error::Error = &errs;
    assert_eq!(e.to_string(), "routing.toml: version: missing key");
    let e: &dyn std::error::Error = &errs.0[0];
    assert!(e.source().is_none());
    assert_eq!(
        OnAllExhausted::NAMES,
        ["sleep_until_earliest_reset", "fail"]
    );
    assert_eq!(OnVersionChange::NAMES, ["self_test", "disable"]);
}
