//! Reads `routing.toml` text into a [`RoutingConfig`] (spec 05 §11).
//!
//! The document is parsed into toml's spanned tree and walked by hand, so every problem is reported with
//! its key path, its position and a fixed text. serde's own messages would quote the value they rejected
//! (spec 10 §9.2). The walk keeps going after a problem, so one run reports all of them; a rule between keys
//! is skipped when one of its keys already failed, so one mistake gives one error.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::str::FromStr;

use daromadar_types::ProviderId;
use daromadar_types::config::DurationMs;
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use super::{
    Defaults, OnVersionChange, Position, ProviderConfig, ProviderModels, Role, RoutingConfig,
    RoutingError, RoutingErrorKind as Kind, RoutingErrors, Sessions, Tribunal,
};
use crate::types::{AuthMode, Effort, ProviderKind};

type Value<'i> = Spanned<DeValue<'i>>;

const TOP_KEYS: &[&str] = &[
    "version",
    "defaults",
    "sessions",
    "roles",
    "providers",
    "tribunal",
];
const DEFAULTS_KEYS: &[&str] = &[
    "role",
    "sticky",
    "max_transient_retries",
    "on_all_exhausted",
    "unknown_reset_cooldown",
    "max_unknown_reset_cooldown",
    "turn_timeout",
    "idle_timeout",
    "startup_timeout",
    "pause_grace",
    "interrupt_grace",
    "kill_grace",
    "slot_wait",
];
const SESSIONS_KEYS: &[&str] = &["resume", "resume_max_idle"];
const ROLE_KEYS: &[&str] = &["chain", "models", "effort"];
const CLAUDE_KEYS: &[&str] = &[
    "kind",
    "enabled",
    "auth",
    "allow_unattended",
    "reserve_utilization",
    "interactive_ceiling",
    "allow_overage",
    "max_concurrent_turns",
    "resume",
    "binary",
    "on_version_change",
    "models",
    "effort",
];
/// Keys §11 defines only for other provider kinds (codex, agy, the API kinds).
const OTHER_KIND_KEYS: &[&str] = &[
    "api_key_handle",
    "quota_probe",
    "usage_poll_max_age",
    "base_url",
    "flavor",
    "max_output_tokens",
    "max_model_requests",
    "prompt_caching",
    "price",
];
const MODELS_KEYS: &[&str] = &["default"];
const TRIBUNAL_KEYS: &[&str] = &["reviewers", "quorum", "timeout"];

const PROVIDER_ID: &str = "a provider id: claude, codex, agy or api:<name>, the name 1 to 63 characters of \
                           a-z, 0-9, '_' and '-' starting with a letter or digit";
const DURATION: &str = "a duration greater than zero: a whole number followed by ms, s, m, h or d, such as \
                        \"30s\"";
const EFFORTS: &str = "low, medium, high, xhigh or max";

/// The interim rule of decision 83 for providers other than claude.
const ONLY_CLAUDE: Kind = Kind::NotUntil {
    milestone: "M6",
    detail: "until then routing.toml holds only the claude provider, with kind claude_cli",
};

/// Which table a key sits in, for the removed names of §11.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Other,
    Tribunal,
}

/// The replacement of a key name an earlier draft had (§11: removed names are unknown-key errors whose
/// message names the replacement).
fn removed(scope: Scope, key: &str) -> Option<&'static str> {
    Some(match key {
        "mcp_tool_timeout_ms" => "mcp.client_timeout in daromadar.toml",
        "resume_max_age_ms" | "resume_max_idle_ms" => {
            "sessions.resume_max_idle, a unit string such as \"1h\""
        }
        "resume_vendor_sessions" => "sessions.resume",
        "turn_timeout_ms" => "defaults.turn_timeout, a unit string such as \"30m\"",
        "idle_timeout_ms" => "defaults.idle_timeout, a unit string such as \"5m\"",
        "pause_grace_ms" => "defaults.pause_grace, a unit string such as \"30s\"",
        "interrupt_grace_ms" => "defaults.interrupt_grace, a unit string such as \"10s\"",
        "kill_grace_ms" => "defaults.kill_grace, a unit string such as \"5s\"",
        "slot_wait_ms" => "defaults.slot_wait, a unit string such as \"10m\"",
        "unknown_reset_cooldown_ms" => {
            "defaults.unknown_reset_cooldown, a unit string such as \"15m\""
        }
        "max_unknown_reset_cooldown_ms" => {
            "defaults.max_unknown_reset_cooldown, a unit string such as \"4h\""
        }
        "usage_poll_max_age_ms" => "usage_poll_max_age, a unit string such as \"10m\"",
        "timeout_ms" if scope == Scope::Tribunal => {
            "tribunal.timeout, a unit string such as \"120s\""
        }
        _ => return None,
    })
}

/// `parent.key`, with the key quoted as TOML does when it is not a bare key (`providers."api:ollama"`).
fn join(parent: &str, key: &str) -> String {
    let bare = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let key = if bare {
        key.to_owned()
    } else {
        format!("{key:?}")
    };
    if parent.is_empty() {
        key
    } else {
        format!("{parent}.{key}")
    }
}

/// A provider id named outside `[providers]`, checked once every provider is known.
struct Reference {
    path: String,
    span: Range<usize>,
    id: ProviderId,
    /// `Some(role name)` for a key of a role's `models` or `effort` (must be in that role's chain);
    /// `None` for a chain entry or a reviewer (must be a defined provider; until M6 that is `claude`, and
    /// another undefined id gets the interim M6 error).
    role: Option<String>,
}

pub(super) fn load(text: &str) -> Result<RoutingConfig, RoutingErrors> {
    let doc = DeTable::parse(text).map_err(|e| {
        RoutingErrors(vec![RoutingError {
            key: String::new(),
            at: e.span().map(|s| Position::at(text, s.start)),
            kind: Kind::Syntax {
                detail: e.message().to_owned(),
            },
        }])
    })?;
    let mut loader = Loader {
        text,
        errors: Vec::new(),
        spans: BTreeMap::new(),
        failed: BTreeSet::new(),
        refs: Vec::new(),
    };
    let cfg = loader.document(doc.get_ref());
    loader.rules(&cfg);
    let mut errors = loader.errors;
    if errors.is_empty() {
        return Ok(cfg);
    }
    errors.sort_by_key(|e| e.at.map(|p| (p.line, p.column)));
    Err(RoutingErrors(errors))
}

struct Loader<'t> {
    text: &'t str,
    errors: Vec<RoutingError>,
    /// The span of every key path read, for errors of rules between keys.
    spans: BTreeMap<String, Range<usize>>,
    /// Every key path with an error.
    failed: BTreeSet<String>,
    refs: Vec<Reference>,
}

impl Loader<'_> {
    fn push(&mut self, key: String, span: Option<Range<usize>>, kind: Kind) {
        let at = span.map(|s| Position::at(self.text, s.start));
        self.failed.insert(key.clone());
        self.errors.push(RoutingError { key, at, kind });
    }

    /// [`Loader::push`] at the recorded span of `key` (none when the key is absent).
    fn push_at(&mut self, key: &str, kind: Kind) {
        let span = self.spans.get(key).cloned();
        self.push(key.to_owned(), span, kind);
    }

    fn wrong(&mut self, path: String, v: &Value<'_>, expected: &'static str) {
        self.push(path, Some(v.span()), Kind::WrongType { expected });
    }

    fn invalid(&mut self, path: String, v: &Value<'_>, expected: &'static str) {
        self.push(path, Some(v.span()), Kind::InvalidValue { expected });
    }

    fn ok(&self, key: &str) -> bool {
        !self.failed.contains(key)
    }

    /// Reports every key of `table` outside `allowed`: as removed (with its replacement), as a key of
    /// another provider kind, or as unknown.
    fn check_keys(
        &mut self,
        path: &str,
        table: &DeTable<'_>,
        allowed: &[&str],
        scope: Scope,
        kind: Option<ProviderKind>,
    ) {
        for (k, _) in table.iter() {
            let name: &str = k.get_ref();
            if allowed.contains(&name) {
                continue;
            }
            let problem = match (removed(scope, name), kind) {
                (Some(replacement), _) => Kind::RemovedKey { replacement },
                (None, Some(kind)) if OTHER_KIND_KEYS.contains(&name) => {
                    Kind::KeyNotForKind { kind }
                }
                (None, _) => Kind::UnknownKey,
            };
            self.push(join(path, name), Some(k.span()), problem);
        }
    }

    /// The value of `key` in `table` and its path; records the span.
    fn get<'a, 'i>(
        &mut self,
        path: &str,
        table: &'a DeTable<'i>,
        key: &str,
    ) -> Option<(String, &'a Value<'i>)> {
        let v = table.get(key)?;
        let p = join(path, key);
        self.spans.insert(p.clone(), v.span());
        Some((p, v))
    }

    /// A required key is absent: reported at the table's position.
    fn missing(&mut self, path: &str, key: &str) {
        let span = self.spans.get(path).cloned();
        self.push(join(path, key), span, Kind::MissingKey);
    }

    fn table<'a, 'i>(
        &mut self,
        path: &str,
        table: &'a DeTable<'i>,
        key: &str,
    ) -> Option<(String, &'a DeTable<'i>)> {
        let (p, v) = self.get(path, table, key)?;
        match v.get_ref() {
            DeValue::Table(t) => Some((p, t)),
            _ => {
                self.wrong(p, v, "a table");
                None
            }
        }
    }

    fn bool(&mut self, path: &str, table: &DeTable<'_>, key: &str, default: bool) -> bool {
        let Some((p, v)) = self.get(path, table, key) else {
            return default;
        };
        if let DeValue::Boolean(b) = v.get_ref() {
            *b
        } else {
            self.wrong(p, v, "a boolean");
            default
        }
    }

    fn string(&mut self, path: &str, table: &DeTable<'_>, key: &str) -> Option<String> {
        let (p, v) = self.get(path, table, key)?;
        if let DeValue::String(s) = v.get_ref() {
            Some(s.to_string())
        } else {
            self.wrong(p, v, "a string");
            None
        }
    }

    /// A non-negative integer that fits in `u32`.
    fn uint(&mut self, path: &str, table: &DeTable<'_>, key: &str) -> Option<u32> {
        let (p, v) = self.get(path, table, key)?;
        let DeValue::Integer(i) = v.get_ref() else {
            self.wrong(p, v, "an integer");
            return None;
        };
        let n = u32::from_str_radix(i.as_str(), i.radix()).ok();
        if n.is_none() {
            self.invalid(p, v, "an integer from 0 to 4294967295");
        }
        n
    }

    /// A number in 0..=1; an integer (`1`) is accepted too.
    fn fraction(&mut self, path: &str, table: &DeTable<'_>, key: &str, default: f64) -> f64 {
        let Some((p, v)) = self.get(path, table, key) else {
            return default;
        };
        let n = match v.get_ref() {
            DeValue::Float(f) => f.as_str().parse::<f64>().ok(),
            DeValue::Integer(i) => u8::from_str_radix(i.as_str(), i.radix())
                .ok()
                .map(f64::from),
            _ => {
                self.wrong(p, v, "a number");
                return default;
            }
        };
        match n.filter(|n| (0.0..=1.0).contains(n)) {
            Some(n) => n,
            None => {
                self.invalid(p, v, "a number from 0 to 1");
                default
            }
        }
    }

    /// A duration string greater than zero (spec 10 §9.2 value rule; §11: every duration is > 0).
    fn duration(
        &mut self,
        path: &str,
        table: &DeTable<'_>,
        key: &str,
        default: DurationMs,
    ) -> DurationMs {
        let Some((p, v)) = self.get(path, table, key) else {
            return default;
        };
        let DeValue::String(s) = v.get_ref() else {
            self.wrong(p, v, "a duration string such as \"30s\"");
            return default;
        };
        match s.parse::<DurationMs>() {
            Ok(d) if !d.is_zero() => d,
            _ => {
                self.invalid(p, v, DURATION);
                default
            }
        }
    }

    /// A string naming one value of a string enum.
    fn choice<T: FromStr>(
        &mut self,
        path: &str,
        table: &DeTable<'_>,
        key: &str,
        expected: &'static str,
    ) -> Option<T> {
        let (p, v) = self.get(path, table, key)?;
        let DeValue::String(s) = v.get_ref() else {
            self.wrong(p, v, "a string");
            return None;
        };
        let parsed = s.parse().ok();
        if parsed.is_none() {
            self.invalid(p, v, expected);
        }
        parsed
    }

    fn provider_id(&mut self, path: &str, span: Range<usize>, text: &str) -> Option<ProviderId> {
        let id = ProviderId::parse(text).ok();
        if id.is_none() {
            self.push(
                path.to_owned(),
                Some(span),
                Kind::InvalidValue {
                    expected: PROVIDER_ID,
                },
            );
        }
        id
    }

    /// An array of provider ids (a role's `chain`, `tribunal.reviewers`), each recorded as a reference
    /// to a defined provider.
    fn id_list(&mut self, path: &str, v: &Value<'_>) -> Vec<ProviderId> {
        let DeValue::Array(items) = v.get_ref() else {
            self.wrong(path.to_owned(), v, "an array of provider ids");
            return Vec::new();
        };
        let mut ids = Vec::new();
        for item in items.iter() {
            let DeValue::String(s) = item.get_ref() else {
                self.wrong(path.to_owned(), item, "a provider id string");
                continue;
            };
            if let Some(id) = self.provider_id(path, item.span(), s) {
                self.refs.push(Reference {
                    path: path.to_owned(),
                    span: item.span(),
                    id: id.clone(),
                    role: None,
                });
                ids.push(id);
            }
        }
        ids
    }

    fn document(&mut self, root: &DeTable<'_>) -> RoutingConfig {
        self.check_keys("", root, TOP_KEYS, Scope::Other, None);
        if root.get("version").is_none() {
            self.push("version".into(), None, Kind::MissingKey);
        } else if let Some(n) = self.uint("", root, "version")
            && n != 1
        {
            self.push_at("version", Kind::Rule { rule: "must be 1" });
        }
        let defaults = match self.table("", root, "defaults") {
            Some((p, t)) => self.defaults(&p, t),
            None => Defaults::default(),
        };
        let sessions = match self.table("", root, "sessions") {
            Some((p, t)) => self.sessions(&p, t),
            None => Sessions::default(),
        };
        let roles = match self.table("", root, "roles") {
            Some((p, t)) => self.roles(&p, t),
            None => BTreeMap::new(),
        };
        let providers = match self.table("", root, "providers") {
            Some((p, t)) => self.providers(&p, t),
            None => BTreeMap::new(),
        };
        let tribunal = self
            .table("", root, "tribunal")
            .map(|(p, t)| self.tribunal(&p, t));
        RoutingConfig {
            version: 1,
            defaults,
            sessions,
            roles,
            providers,
            tribunal,
        }
    }

    fn defaults(&mut self, p: &str, t: &DeTable<'_>) -> Defaults {
        self.check_keys(p, t, DEFAULTS_KEYS, Scope::Other, None);
        let d = Defaults::default();
        Defaults {
            role: self.string(p, t, "role").unwrap_or(d.role),
            sticky: self.bool(p, t, "sticky", d.sticky),
            max_transient_retries: self
                .uint(p, t, "max_transient_retries")
                .unwrap_or(d.max_transient_retries),
            on_all_exhausted: self
                .choice(
                    p,
                    t,
                    "on_all_exhausted",
                    "sleep_until_earliest_reset or fail",
                )
                .unwrap_or(d.on_all_exhausted),
            unknown_reset_cooldown: self.duration(
                p,
                t,
                "unknown_reset_cooldown",
                d.unknown_reset_cooldown,
            ),
            max_unknown_reset_cooldown: self.duration(
                p,
                t,
                "max_unknown_reset_cooldown",
                d.max_unknown_reset_cooldown,
            ),
            turn_timeout: self.duration(p, t, "turn_timeout", d.turn_timeout),
            idle_timeout: self.duration(p, t, "idle_timeout", d.idle_timeout),
            startup_timeout: self.duration(p, t, "startup_timeout", d.startup_timeout),
            pause_grace: self.duration(p, t, "pause_grace", d.pause_grace),
            interrupt_grace: self.duration(p, t, "interrupt_grace", d.interrupt_grace),
            kill_grace: self.duration(p, t, "kill_grace", d.kill_grace),
            slot_wait: self.duration(p, t, "slot_wait", d.slot_wait),
        }
    }

    fn sessions(&mut self, p: &str, t: &DeTable<'_>) -> Sessions {
        self.check_keys(p, t, SESSIONS_KEYS, Scope::Other, None);
        let d = Sessions::default();
        Sessions {
            resume: self.bool(p, t, "resume", d.resume),
            resume_max_idle: self.duration(p, t, "resume_max_idle", d.resume_max_idle),
        }
    }

    fn roles(&mut self, p: &str, t: &DeTable<'_>) -> BTreeMap<String, Role> {
        let mut roles = BTreeMap::new();
        for (k, v) in t.iter() {
            let name: &str = k.get_ref();
            let rp = join(p, name);
            self.spans.insert(rp.clone(), k.span());
            if let DeValue::Table(rt) = v.get_ref() {
                let role = self.role(&rp, name, rt);
                roles.insert(name.to_owned(), role);
            } else {
                self.wrong(rp, v, "a table");
            }
        }
        roles
    }

    fn role(&mut self, p: &str, name: &str, t: &DeTable<'_>) -> Role {
        self.check_keys(p, t, ROLE_KEYS, Scope::Other, None);
        let chain = match self.get(p, t, "chain") {
            Some((cp, v)) => self.id_list(&cp, v),
            None => {
                self.missing(p, "chain");
                Vec::new()
            }
        };
        let mut role = Role {
            chain,
            ..Role::default()
        };
        for key in ["models", "effort"] {
            let Some((tp, table)) = self.table(p, t, key) else {
                continue;
            };
            for (k, v) in table.iter() {
                let kp = join(&tp, k.get_ref());
                let Some(id) = self.provider_id(&kp, k.span(), k.get_ref()) else {
                    continue;
                };
                let DeValue::String(s) = v.get_ref() else {
                    self.wrong(kp, v, "a string");
                    continue;
                };
                if key == "models" {
                    role.models.insert(id.clone(), s.to_string());
                } else if let Ok(effort) = s.parse::<Effort>() {
                    role.effort.insert(id.clone(), effort);
                } else {
                    self.invalid(kp, v, EFFORTS);
                    continue;
                }
                self.refs.push(Reference {
                    path: kp,
                    span: k.span(),
                    id,
                    role: Some(name.to_owned()),
                });
            }
        }
        role
    }

    fn providers(&mut self, p: &str, t: &DeTable<'_>) -> BTreeMap<ProviderId, ProviderConfig> {
        let mut providers = BTreeMap::new();
        for (k, v) in t.iter() {
            let key: &str = k.get_ref();
            let pp = join(p, key);
            self.spans.insert(pp.clone(), k.span());
            let Some(id) = self.provider_id(&pp, k.span(), key) else {
                continue;
            };
            let DeValue::Table(pt) = v.get_ref() else {
                self.wrong(pp, v, "a table");
                continue;
            };
            if id == ProviderId::claude() {
                let cfg = self.claude(&pp, pt);
                providers.insert(id, cfg);
            } else {
                self.push(pp, Some(k.span()), ONLY_CLAUDE);
            }
        }
        providers
    }

    /// `[providers.claude]`.
    fn claude(&mut self, p: &str, t: &DeTable<'_>) -> ProviderConfig {
        let kind = ProviderKind::ClaudeCli;
        self.check_keys(p, t, CLAUDE_KEYS, Scope::Other, Some(kind));
        match self.choice::<ProviderKind>(
            p,
            t,
            "kind",
            "claude_cli, codex_cli, agy_cli, anthropic_messages or openai_chat",
        ) {
            Some(ProviderKind::ClaudeCli) => {}
            Some(_) => self.push_at(&join(p, "kind"), ONLY_CLAUDE),
            None if t.get("kind").is_none() => self.missing(p, "kind"),
            None => {}
        }
        let auth = match self.choice::<AuthMode>(p, t, "auth", "subscription or api_key") {
            None => AuthMode::Subscription,
            Some(AuthMode::OauthToken) => {
                self.push_at(
                    &join(p, "auth"),
                    Kind::NotUntil {
                        milestone: "M4",
                        detail: "auth = \"oauth_token\" keeps its setup token in the vault",
                    },
                );
                AuthMode::OauthToken
            }
            Some(AuthMode::None) => {
                self.push_at(
                    &join(p, "auth"),
                    Kind::Rule {
                        rule: "auth = \"none\" is only for openai_chat providers with a loopback base_url",
                    },
                );
                AuthMode::None
            }
            Some(auth) => auth,
        };
        let resume = match self.get(p, t, "resume") {
            None => None,
            Some((rp, v)) => match v.get_ref() {
                DeValue::Boolean(true) => {
                    self.push(
                        rp,
                        Some(v.span()),
                        Kind::NotUntil {
                            milestone: "M2b",
                            detail: "vendor-session resume for claude; leave the key out or set it to false",
                        },
                    );
                    Some(true)
                }
                DeValue::Boolean(false) => Some(false),
                _ => {
                    self.wrong(rp, v, "a boolean");
                    None
                }
            },
        };
        let max_concurrent_turns = match self.uint(p, t, "max_concurrent_turns") {
            Some(0) => {
                self.push_at(
                    &join(p, "max_concurrent_turns"),
                    Kind::InvalidValue {
                        expected: "an integer of at least 1",
                    },
                );
                1
            }
            Some(n) => n,
            None => 1,
        };
        let models = match self.table(p, t, "models") {
            Some((mp, mt)) => {
                self.check_keys(&mp, mt, MODELS_KEYS, Scope::Other, None);
                ProviderModels {
                    default: self.string(&mp, mt, "default").unwrap_or_default(),
                }
            }
            None => ProviderModels::default(),
        };
        let effort = match self.get(p, t, "effort") {
            Some((ep, v)) => match v.get_ref() {
                DeValue::String(s) if s.is_empty() => None,
                DeValue::String(s) => {
                    let effort = s.parse::<Effort>().ok();
                    if effort.is_none() {
                        self.invalid(ep, v, "low, medium, high, xhigh, max or \"\"");
                    }
                    effort
                }
                _ => {
                    self.wrong(ep, v, "a string");
                    None
                }
            },
            None => None,
        };
        ProviderConfig {
            kind,
            enabled: self.bool(p, t, "enabled", true),
            auth,
            allow_unattended: self.bool(p, t, "allow_unattended", false),
            reserve_utilization: self.fraction(p, t, "reserve_utilization", 0.8),
            interactive_ceiling: self.fraction(p, t, "interactive_ceiling", 1.0),
            allow_overage: self.bool(p, t, "allow_overage", false),
            max_concurrent_turns,
            resume,
            binary: self.string(p, t, "binary").unwrap_or_default(),
            on_version_change: self
                .choice(p, t, "on_version_change", "self_test or disable")
                .unwrap_or(OnVersionChange::SelfTest),
            models,
            effort,
        }
    }

    fn tribunal(&mut self, p: &str, t: &DeTable<'_>) -> Tribunal {
        self.check_keys(p, t, TRIBUNAL_KEYS, Scope::Tribunal, None);
        let reviewers = match self.get(p, t, "reviewers") {
            Some((rp, v)) => self.id_list(&rp, v),
            None => {
                self.missing(p, "reviewers");
                Vec::new()
            }
        };
        let quorum = self.uint(p, t, "quorum");
        if t.get("quorum").is_none() {
            self.missing(p, "quorum");
        }
        Tribunal {
            reviewers,
            quorum: quorum.unwrap_or(0),
            timeout: self.duration(p, t, "timeout", DurationMs::from_ms(120_000)),
        }
    }

    /// The rules of §11 between keys.
    fn rules(&mut self, cfg: &RoutingConfig) {
        let a_role_failed = self.failed.iter().any(|k| k.starts_with("roles."));
        if cfg.roles.is_empty() && self.ok("roles") && !a_role_failed {
            self.push_at(
                "roles",
                Kind::Rule {
                    rule: "at least one role must be defined under [roles]",
                },
            );
        }
        let default_role = join("roles", &cfg.defaults.role);
        if !cfg.roles.contains_key(&cfg.defaults.role)
            && self.ok("roles")
            && self.ok("defaults")
            && self.ok("defaults.role")
            && self.ok(&default_role)
        {
            self.push_at(
                "defaults.role",
                Kind::Rule {
                    rule: "must name a role defined under [roles]",
                },
            );
        }
        for r in std::mem::take(&mut self.refs) {
            let kind = match &r.role {
                None => {
                    // A table that failed (another provider's M6 error among them) already carries the
                    // error; the reference adds none.
                    let defined = cfg.providers.contains_key(&r.id)
                        || !self.ok("providers")
                        || !self.ok(&join("providers", r.id.as_str()));
                    if defined {
                        None
                    } else if r.id == ProviderId::claude() {
                        Some(Kind::Rule {
                            rule: "names a provider that [providers] does not define",
                        })
                    } else {
                        // §11's interim rule: another provider id names M6 wherever it appears, so the
                        // owner is not sent to add a table that would fail in turn.
                        Some(ONLY_CLAUDE)
                    }
                }
                Some(role) => {
                    let in_chain = cfg
                        .roles
                        .get(role)
                        .is_some_and(|ro| ro.chain.contains(&r.id));
                    (!in_chain && self.ok(&join(&join("roles", role), "chain"))).then_some(
                        Kind::Rule {
                            rule: "names a provider that is not in this role's chain",
                        },
                    )
                }
            };
            if let Some(kind) = kind {
                self.push(r.path, Some(r.span), kind);
            }
        }
        let d = &cfg.defaults;
        let order = [
            (
                "defaults.startup_timeout",
                d.startup_timeout,
                "defaults.idle_timeout",
                d.idle_timeout,
                "defaults.startup_timeout must not be longer than defaults.idle_timeout",
            ),
            (
                "defaults.idle_timeout",
                d.idle_timeout,
                "defaults.turn_timeout",
                d.turn_timeout,
                "defaults.idle_timeout must not be longer than defaults.turn_timeout",
            ),
        ];
        for (short, short_value, long, long_value, rule) in order {
            if short_value > long_value && self.ok(short) && self.ok(long) {
                let at = if self.spans.contains_key(short) {
                    short
                } else {
                    long
                };
                self.push_at(at, Kind::Rule { rule });
            }
        }
        for (id, p) in &cfg.providers {
            let reserve = join(&join("providers", id.as_str()), "reserve_utilization");
            let ceiling = join(&join("providers", id.as_str()), "interactive_ceiling");
            if p.reserve_utilization > p.interactive_ceiling
                && self.ok(&reserve)
                && self.ok(&ceiling)
            {
                let at = if self.spans.contains_key(&reserve) {
                    reserve
                } else {
                    ceiling
                };
                self.push_at(
                    &at,
                    Kind::Rule {
                        rule: "reserve_utilization must not be greater than interactive_ceiling",
                    },
                );
            }
        }
        if let Some(t) = &cfg.tribunal {
            let fits =
                usize::try_from(t.quorum).is_ok_and(|q| (1..=t.reviewers.len()).contains(&q));
            if !fits && self.ok("tribunal.quorum") && self.ok("tribunal.reviewers") {
                self.push_at(
                    "tribunal.quorum",
                    Kind::Rule {
                        rule: "tribunal.quorum must be from 1 to the number of reviewers",
                    },
                );
            }
        }
    }
}
