//! `policy.toml`: its serde types, the M2 refusals and the canonical encoding of [`PolicyConfig`]
//! (spec 07 §6.1, §6.2, §8.3, §8.4).
//!
//! [`PolicyToml::parse`] reads the file text the daemon hands over (the crate reads no files). Unknown keys
//! anywhere are a load error. It checks what does not need the rule compiler: the version, the budgets, the
//! trust origins, and the interim refusals of spec 07 §6.1 "By milestone": until `m4-policy` builds them,
//! `preset = "strict"`, a rule with a non-empty `overrides` and a non-empty `cedar_files` fail with
//! [`PolicyLoadError::UntilM4Policy`], whose message names `m4-policy` (`serve` exits 78). A `[lint]` table
//! loads into [`PolicyConfig`] and the policy hash and has no effect at M2. The rule checks (ids, actions,
//! patterns, applicability) belong to the compiler.
//!
//! [`PolicyConfig`] is the part of the file that the evaluator reads at run time and that the policy hash
//! covers besides the generated Cedar text: budgets, trust origins and the lint list. Its canonical encoding
//! ([`PolicyConfig::canon_record`], canon domain [`POLICY_CONFIG_DOMAIN`]) is:
//!
//! | tag | type | field |
//! |---|---|---|
//! | 1 | `U64` | `budgets.max_run_tokens` |
//! | 2 | `List<U64>` | `budgets.soft_run_tokens`, ascending |
//! | 3 | `U64` | `budgets.reserve_tokens_per_turn` |
//! | 4 | `U32` | `budgets.max_turns_per_run` |
//! | 5 | `U32` | `budgets.max_consecutive_tool_errors` |
//! | 6 | `U64` | `budgets.max_cache_read_input_tokens_per_turn` |
//! | 7 | `U32` | `budgets.max_unknown_usage_turns` |
//! | 8 | `Set<Str>` | `trust.origins` (normalised origins) |
//! | 9 | `Set<Str>` | `trust.tool_origins` (normalised origins) |
//! | 10 | `Set<Str>` | `lint.flag_binaries` |
//!
//! Duplicates in the three lists are dropped at parse, so the sets hold distinct values and their order in the
//! file does not change the hash.

use std::collections::BTreeSet;

use daromadar_types::canon::{CanonError, Encoder, Record, Value};
use serde::Deserialize;

use crate::budget::BudgetConfig;
use crate::bundle::PolicyLoadError;
use crate::request::NormOrigin;

/// Canon domain of the [`PolicyConfig`] record inside the policy hash (spec 07 §8.4).
pub const POLICY_CONFIG_DOMAIN: &str = "daromadar.policy-config.v1";

/// The default `[trust].origins`: the package registries of spec 07 §6.1, trusted for workspace-container
/// egress only (§10.4 class 3w).
pub const DEFAULT_TRUST_ORIGINS: &[&str] = &[
    "https://pypi.org",
    "https://files.pythonhosted.org",
    "https://registry.npmjs.org",
    "https://crates.io",
    "https://static.crates.io",
    "https://index.crates.io",
    "https://github.com",
    "https://codeload.github.com",
    "https://objects.githubusercontent.com",
    "https://proxy.golang.org",
    "https://sum.golang.org",
];

/// The default `[lint].flag_binaries` (spec 07 §6.1, §6.6; advisory only).
pub const DEFAULT_FLAG_BINARIES: &[&str] = &[
    "sudo", "su", "mount", "ssh", "scp", "docker", "podman", "nc",
];

/// The only `policy.toml` version this build reads.
pub const POLICY_TOML_VERSION: u32 = 1;

/// `preset` (spec 07 §6.1, §7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// The default preset (§7.2).
    #[default]
    Balanced,
    /// Everything except reads asks (§7.3); refused until `m4-policy`.
    Strict,
    /// Guardrails only.
    None,
}

impl Preset {
    /// `"balanced"`, `"strict"` or `"none"`: the `preset` value of `NewPolicyVersion`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Preset::Balanced => "balanced",
            Preset::Strict => "strict",
            Preset::None => "none",
        }
    }
}

/// `[preset_options]` (spec 07 §6.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresetOptions {
    /// Preset rule ids to drop entirely (never guardrails).
    pub disable: Vec<String>,
}

/// `[guardrails]` (spec 07 §6.1). Address ranges are not set here (`daromadar.toml
/// egress.extra_blocked_cidrs`), so a `blocked_cidrs` key is an unknown key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GuardrailsToml {
    /// Host patterns added to the built-in blocked hosts (§7.1).
    pub blocked_domains: Vec<String>,
}

/// `[trust]` as written (spec 07 §6.1). An omitted `origins` key means [`DEFAULT_TRUST_ORIGINS`]; `[]` means
/// none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrustToml {
    /// Exact origins trusted for workspace-container egress only (§10.4 class 3w).
    pub origins: Option<Vec<String>>,
    /// Exact origins added to every run's trusted host set for tool-level destinations (§10.4 class 3).
    pub tool_origins: Vec<String>,
}

/// `[lint]` as written (spec 07 §6.1, §6.6). An omitted `flag_binaries` key means [`DEFAULT_FLAG_BINARIES`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LintToml {
    /// Display labels that draw an advisory warning.
    pub flag_binaries: Option<Vec<String>>,
}

/// `effect` of a rule (spec 07 §6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleEffect {
    /// A plain permit.
    Allow,
    /// A permit with `@ask`.
    Ask,
    /// A forbid.
    Forbid,
}

/// One `[[rules]]` entry as written (spec 07 §6.2). The compiler checks ids, actions, patterns and
/// applicability; parsing only checks the shape.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleToml {
    /// `^[a-z0-9][a-z0-9_.-]{0,63}$`, unique; the prefixes `guard-`, `bal-`, `str-` are reserved.
    pub id: String,
    /// Cedar action names (§3); non-empty.
    pub actions: Vec<String>,
    /// `allow`, `ask` or `forbid`.
    pub effect: RuleEffect,
    /// Required for `ask` and `forbid`; at most 300 characters.
    #[serde(default)]
    pub reason: Option<String>,
    /// Host patterns (§6.3).
    #[serde(default)]
    pub domains: Vec<String>,
    /// HTTP methods.
    #[serde(default)]
    pub methods: Vec<String>,
    /// Matched against `context.binary` (advisory for shell commands).
    #[serde(default)]
    pub binaries: Vec<String>,
    /// Exact paths or `<dir>/**`.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Exact handles or `vault://<ns>/*`.
    #[serde(default)]
    pub handles: Vec<String>,
    /// Trigger origins.
    #[serde(default)]
    pub triggers: Vec<String>,
    /// `egress_connect` sources.
    #[serde(default)]
    pub sources: Vec<String>,
    /// `true`: only when the run is tainted; `false`: only when untainted; omitted: either.
    #[serde(default)]
    pub tainted: Option<bool>,
    /// The same three-way choice on `context.destination_trusted`.
    #[serde(default)]
    pub destination_trusted: Option<bool>,
    /// Allow rules only: the ask rules this rule carves out of (§6.5); refused until `m4-policy`.
    #[serde(default)]
    pub overrides: Vec<String>,
}

/// The whole `policy.toml` (spec 07 §6.1), as parsed by [`PolicyToml::parse`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyToml {
    /// Required; only [`POLICY_TOML_VERSION`] is accepted.
    pub version: u32,
    /// `balanced` (default), `strict` or `none`.
    #[serde(default)]
    pub preset: Preset,
    /// Extra raw Cedar files, relative to `<config dir>/policies/`; must be empty until `m4-policy`.
    #[serde(default)]
    pub cedar_files: Vec<String>,
    /// `[preset_options]`.
    #[serde(default)]
    pub preset_options: PresetOptions,
    /// `[trust]`.
    #[serde(default)]
    pub trust: TrustToml,
    /// `[guardrails]`.
    #[serde(default)]
    pub guardrails: GuardrailsToml,
    /// `[lint]`.
    #[serde(default)]
    pub lint: LintToml,
    /// `[budgets]` (§12.1).
    #[serde(default)]
    pub budgets: BudgetConfig,
    /// `[[rules]]`, in file order.
    #[serde(default)]
    pub rules: Vec<RuleToml>,
}

impl PolicyToml {
    /// Parses `policy.toml` text and applies the checks that need no compiler, in this order: TOML shape
    /// (unknown keys included), version, the `m4-policy` refusals (`preset = "strict"`, then `overrides`,
    /// then `cedar_files`), budgets, trust origins.
    ///
    /// # Errors
    ///
    /// [`PolicyLoadError::Toml`], [`Version`](PolicyLoadError::Version),
    /// [`UntilM4Policy`](PolicyLoadError::UntilM4Policy), [`Budgets`](PolicyLoadError::Budgets) or
    /// [`TrustOrigin`](PolicyLoadError::TrustOrigin).
    ///
    /// ```
    /// use daromadar_policy::config::{PolicyToml, Preset};
    /// let file = PolicyToml::parse("version = 1\n")?;
    /// assert_eq!(file.preset, Preset::Balanced);
    /// assert_eq!(file.config()?.trust.origins.len(), 11);
    /// assert!(PolicyToml::parse("version = 1\npreset = \"strict\"\n").is_err());
    /// # Ok::<(), daromadar_policy::PolicyLoadError>(())
    /// ```
    pub fn parse(text: &str) -> Result<PolicyToml, PolicyLoadError> {
        let file: PolicyToml = toml::from_str(text).map_err(|e| toml_error(text, &e))?;
        if file.version != POLICY_TOML_VERSION {
            return Err(PolicyLoadError::Version(file.version));
        }
        if file.preset == Preset::Strict {
            return Err(PolicyLoadError::UntilM4Policy("preset = \"strict\""));
        }
        if file.rules.iter().any(|r| !r.overrides.is_empty()) {
            return Err(PolicyLoadError::UntilM4Policy("overrides"));
        }
        if !file.cedar_files.is_empty() {
            return Err(PolicyLoadError::UntilM4Policy("cedar_files"));
        }
        file.config()?;
        Ok(file)
    }

    /// The run-time part of the file: budgets, normalised trust origins and the lint list.
    ///
    /// # Errors
    ///
    /// [`PolicyLoadError::Budgets`] when `[budgets]` breaks spec 07 §12.1 (a zero limit, or soft thresholds
    /// that are not ascending, zero or below `max_run_tokens`); [`PolicyLoadError::TrustOrigin`] for a trust
    /// entry that is not a normalised `http`/`https` origin (`null` included).
    pub fn config(&self) -> Result<PolicyConfig, PolicyLoadError> {
        self.budgets
            .validate()
            .map_err(|msg| PolicyLoadError::Budgets(msg.to_owned()))?;
        let origins = match &self.trust.origins {
            Some(list) => trust_set(list)?,
            None => trust_set(DEFAULT_TRUST_ORIGINS)?,
        };
        let tool_origins = trust_set(&self.trust.tool_origins)?;
        let flag_binaries = match &self.lint.flag_binaries {
            Some(list) => list.iter().cloned().collect(),
            None => DEFAULT_FLAG_BINARIES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        };
        Ok(PolicyConfig {
            budgets: self.budgets.clone(),
            trust: TrustConfig {
                origins,
                tool_origins,
            },
            lint: LintConfig { flag_binaries },
        })
    }
}

fn trust_set<S: AsRef<str>>(list: &[S]) -> Result<BTreeSet<String>, PolicyLoadError> {
    list.iter()
        .map(|entry| {
            let entry = entry.as_ref();
            match NormOrigin::parse(entry) {
                Ok(o) if !o.is_null() => Ok(o.as_str().to_owned()),
                _ => Err(PolicyLoadError::TrustOrigin(entry.to_owned())),
            }
        })
        .collect()
}

/// A TOML error with its 1-based line and column (spec 07 §8.3 `Toml`). The message is the parser's own
/// text, which names keys and expected types, never the values.
fn toml_error(text: &str, e: &toml::de::Error) -> PolicyLoadError {
    let at = e.span().map_or(0, |s| s.start).min(text.len());
    let before = text.get(..at).unwrap_or("");
    let line = before.matches('\n').count() + 1;
    let col = before
        .rsplit_once('\n')
        .map_or(before, |(_, tail)| tail)
        .chars()
        .count()
        + 1;
    PolicyLoadError::Toml {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        col: u32::try_from(col).unwrap_or(u32::MAX),
        msg: e.message().to_owned(),
    }
}

/// The trust origins of the active policy (spec 07 §10.4 classes 3 and 3w), read at evaluation time and never
/// copied onto a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustConfig {
    /// `[trust].origins`: workspace-container egress only (class 3w).
    pub origins: BTreeSet<String>,
    /// `[trust].tool_origins`: every run's trusted host set for tool-level destinations (class 3).
    pub tool_origins: BTreeSet<String>,
}

impl Default for TrustConfig {
    /// The defaults of an omitted `[trust]` table: the registry origins and no tool origins.
    fn default() -> Self {
        TrustConfig {
            origins: DEFAULT_TRUST_ORIGINS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            tool_origins: BTreeSet::new(),
        }
    }
}

impl TrustConfig {
    /// The non-fatal `TRUST_SHARED_HOST` warnings (spec 07 §6.1): one per `tool_origins` entry that is also a
    /// default registry origin, whose content third parties control. `policy check` and activation show them.
    pub fn shared_host_warnings(&self) -> Vec<String> {
        self.tool_origins
            .iter()
            .filter(|o| DEFAULT_TRUST_ORIGINS.contains(&o.as_str()))
            .map(|o| {
                format!("TRUST_SHARED_HOST: tool_origins entry {o} serves third-party content")
            })
            .collect()
    }
}

/// The advisory lint list (spec 07 §6.6). It never changes a verdict and has no effect at M2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LintConfig {
    /// Display labels of `workspace_exec` that draw `Warning::LintBinary`.
    pub flag_binaries: BTreeSet<String>,
}

impl Default for LintConfig {
    fn default() -> Self {
        LintConfig {
            flag_binaries: DEFAULT_FLAG_BINARIES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

/// The run-time configuration of a compiled policy (spec 07 §8.4): what the evaluator reads besides the
/// Cedar text, and what the policy hash covers besides it. [`Default`] is the configuration of a
/// `policy.toml` that sets nothing but `version = 1`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicyConfig {
    /// `[budgets]` (§12.1), validated.
    pub budgets: BudgetConfig,
    /// `[trust]` (§10.4), normalised.
    pub trust: TrustConfig,
    /// `[lint]` (§6.6).
    pub lint: LintConfig,
}

impl PolicyConfig {
    /// The canonical record of this configuration (domain [`POLICY_CONFIG_DOMAIN`], tags in the module docs).
    ///
    /// # Errors
    ///
    /// [`CanonError::TooLarge`] when the encoding exceeds `canon::MAX_LEN`.
    pub fn canon_record(&self) -> Result<Record, CanonError> {
        let b = &self.budgets;
        let mut e = Encoder::new(POLICY_CONFIG_DOMAIN)?;
        e.field(1, Value::U64(b.max_run_tokens))?
            .field(
                2,
                Value::List(b.soft_run_tokens.iter().map(|t| Value::U64(*t)).collect()),
            )?
            .field(3, Value::U64(b.reserve_tokens_per_turn))?
            .field(4, Value::U32(b.max_turns_per_run))?
            .field(5, Value::U32(b.max_consecutive_tool_errors))?
            .field(6, Value::U64(b.max_cache_read_input_tokens_per_turn))?
            .field(7, Value::U32(b.max_unknown_usage_turns))?
            .field(8, Value::Set(strs(&self.trust.origins)))?
            .field(9, Value::Set(strs(&self.trust.tool_origins)))?
            .field(10, Value::Set(strs(&self.lint.flag_binaries)))?;
        Ok(e.finish_record())
    }
}

/// The canon `Str` values of a set of strings.
fn strs(set: &BTreeSet<String>) -> Vec<Value<'_>> {
    set.iter().map(|s| Value::Str(s.as_str())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<PolicyToml, PolicyLoadError> {
        PolicyToml::parse(text)
    }

    #[test]
    fn minimal_file_gives_the_defaults() {
        let f = parse("version = 1\n").unwrap();
        assert_eq!(f.preset, Preset::Balanced);
        assert!(f.rules.is_empty() && f.cedar_files.is_empty());
        let cfg = f.config().unwrap();
        assert_eq!(cfg, PolicyConfig::default());
        assert_eq!(cfg.budgets, BudgetConfig::default());
        assert_eq!(cfg.lint.flag_binaries.len(), 8);
    }

    // T8 (config half): the default registry origins, an explicit empty list, and the shared-host warning.
    #[test]
    fn t8_default_trust_origins() {
        let cfg = parse("version = 1\n").unwrap().config().unwrap();
        assert_eq!(cfg.trust.origins.len(), 11);
        for o in DEFAULT_TRUST_ORIGINS {
            assert!(cfg.trust.origins.contains(*o));
            assert_eq!(NormOrigin::parse(o).unwrap().as_str(), *o);
        }
        assert!(cfg.trust.tool_origins.is_empty());
        assert!(cfg.trust.shared_host_warnings().is_empty());
        let none = parse("version = 1\n[trust]\norigins = []\n")
            .unwrap()
            .config()
            .unwrap();
        assert!(none.trust.origins.is_empty());
        let shared = parse("version = 1\n[trust]\ntool_origins = [\"https://github.com\"]\n")
            .unwrap()
            .config()
            .unwrap();
        let warnings = shared.trust.shared_host_warnings();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("TRUST_SHARED_HOST"));
        let own = parse("version = 1\n[trust]\ntool_origins = [\"https://docs.example\"]\n")
            .unwrap()
            .config()
            .unwrap();
        assert!(own.trust.shared_host_warnings().is_empty());
    }

    #[test]
    fn t8_null_and_unnormalised_trust_origins_rejected() {
        for bad in [
            "null",
            "https://GitHub.com",
            "https://github.com:443",
            "ftp://x.test",
            "github.com",
        ] {
            for key in ["origins", "tool_origins"] {
                let text = format!("version = 1\n[trust]\n{key} = [\"{bad}\"]\n");
                assert!(
                    matches!(parse(&text), Err(PolicyLoadError::TrustOrigin(e)) if e == bad),
                    "{key} = {bad}"
                );
            }
        }
    }

    // C2, config-level cases: unknown key, bad version, budgets, `[guardrails] blocked_cidrs`.
    #[test]
    fn c2_unknown_keys_are_toml_errors() {
        for text in [
            "version = 1\ncolour = \"red\"\n",
            "version = 1\n[guardrails]\nblocked_cidrs = [\"10.0.0.0/8\"]\n",
            "version = 1\n[budgets]\nmax_tokens = 5\n",
            "version = 1\n[trust]\nhosts = []\n",
            "version = 1\n[lint]\nflag = []\n",
            "version = 1\n[preset_options]\nenable = []\n",
            "version = 1\n[[rules]]\nid = \"a\"\nactions = [\"interact\"]\neffect = \"allow\"\nwhen = \"x\"\n",
        ] {
            assert!(
                matches!(parse(text), Err(PolicyLoadError::Toml { .. })),
                "{text}"
            );
        }
    }

    #[test]
    fn c2_toml_error_position_and_message() {
        let err = parse("version = 1\n\n[guardrails]\nblocked_cidrs = []\n").unwrap_err();
        let PolicyLoadError::Toml { line, col, msg } = &err else {
            panic!("{err:?}")
        };
        assert_eq!((*line, *col), (4, 1));
        assert!(msg.contains("blocked_cidrs"), "{msg}");
        assert!(err.to_string().starts_with("policy.toml: "));
        // A syntax error and a missing required key.
        assert!(matches!(
            parse("version = \n"),
            Err(PolicyLoadError::Toml { line: 1, .. })
        ));
        assert!(matches!(
            parse("preset = \"none\"\n"),
            Err(PolicyLoadError::Toml { .. })
        ));
        assert!(matches!(
            parse("version = 1\npreset = \"loose\"\n"),
            Err(PolicyLoadError::Toml { .. })
        ));
        assert!(matches!(
            parse(
                "version = 1\n[[rules]]\nid = \"a\"\nactions = [\"interact\"]\neffect = \"maybe\"\n"
            ),
            Err(PolicyLoadError::Toml { .. })
        ));
    }

    #[test]
    fn c2_bad_version() {
        assert!(matches!(
            parse("version = 2\n"),
            Err(PolicyLoadError::Version(2))
        ));
        assert!(matches!(
            parse("version = 0\n"),
            Err(PolicyLoadError::Version(0))
        ));
        assert_eq!(
            PolicyLoadError::Version(2).to_string(),
            "unsupported policy.toml version 2"
        );
    }

    #[test]
    fn c2_budget_rules() {
        for text in [
            "version = 1\n[budgets]\nmax_run_tokens = 100\nsoft_run_tokens = [100]\n",
            "version = 1\n[budgets]\nmax_run_tokens = 100\nsoft_run_tokens = [150]\n",
            "version = 1\n[budgets]\nsoft_run_tokens = [300000, 200000]\n",
            "version = 1\n[budgets]\nsoft_run_tokens = [0]\n",
            "version = 1\n[budgets]\nmax_turns_per_run = 0\n",
            "version = 1\n[budgets]\nmax_run_tokens = 0\nsoft_run_tokens = []\n",
        ] {
            assert!(
                matches!(parse(text), Err(PolicyLoadError::Budgets(_))),
                "{text}"
            );
        }
        let ok =
            parse("version = 1\n[budgets]\nmax_run_tokens = 1000\nsoft_run_tokens = []\n").unwrap();
        assert!(ok.config().unwrap().budgets.soft_run_tokens.is_empty());
    }

    #[test]
    fn until_m4_policy_refusals() {
        let strict = parse("version = 1\npreset = \"strict\"\n").unwrap_err();
        assert!(matches!(
            strict,
            PolicyLoadError::UntilM4Policy("preset = \"strict\"")
        ));
        assert_eq!(
            strict.to_string(),
            "preset = \"strict\" arrives with m4-policy"
        );
        let overrides = parse(
            "version = 1\n[[rules]]\nid = \"linear-api\"\nactions = [\"http_mutate\"]\neffect = \"allow\"\n\
             overrides = [\"bal-http-mutate\"]\n",
        )
        .unwrap_err();
        assert!(matches!(
            overrides,
            PolicyLoadError::UntilM4Policy("overrides")
        ));
        assert!(overrides.to_string().contains("m4-policy"));
        let files = parse("version = 1\ncedar_files = [\"custom.cedar\"]\n").unwrap_err();
        assert!(matches!(
            files,
            PolicyLoadError::UntilM4Policy("cedar_files")
        ));
        assert!(files.to_string().contains("m4-policy"));
        // The other values load: `none`, an empty `overrides`, an empty `cedar_files`.
        let none = parse("version = 1\npreset = \"none\"\ncedar_files = []\n").unwrap();
        assert_eq!(none.preset.as_str(), "none");
        let empty = parse(
            "version = 1\n[[rules]]\nid = \"a\"\nactions = [\"interact\"]\neffect = \"allow\"\noverrides = []\n",
        )
        .unwrap();
        assert_eq!(empty.rules.len(), 1);
        // A non-default `[lint]` list loads and changes the policy hash; its order in the file does not.
        let hash = |text: &str| {
            let cfg = parse(text).unwrap().config().unwrap();
            crate::hash::policy_hash(crate::schema::schema_text(), "", &cfg).unwrap()
        };
        let default = hash("version = 1\n");
        let lint = hash("version = 1\n[lint]\nflag_binaries = [\"sudo\", \"curl\"]\n");
        assert_ne!(default, lint);
        assert_eq!(
            lint,
            hash("version = 1\n[lint]\nflag_binaries = [\"curl\", \"sudo\"]\n")
        );
    }

    #[test]
    fn lint_table_loads_and_dedupes() {
        let cfg = parse("version = 1\n[lint]\nflag_binaries = [\"sudo\", \"curl\", \"sudo\"]\n")
            .unwrap()
            .config()
            .unwrap();
        assert_eq!(
            cfg.lint
                .flag_binaries
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["curl", "sudo"]
        );
        let empty = parse("version = 1\n[lint]\nflag_binaries = []\n")
            .unwrap()
            .config()
            .unwrap();
        assert!(empty.lint.flag_binaries.is_empty());
    }

    #[test]
    fn rules_parse_with_every_key() {
        let f = parse(
            "version = 1\npreset = \"none\"\n[preset_options]\ndisable = [\"bal-net-read\"]\n\
             [guardrails]\nblocked_domains = [\"*.corp.example\"]\n\
             [[rules]]\nid = \"r1\"\nactions = [\"http_get\", \"http_mutate\"]\neffect = \"ask\"\nreason = \"why\"\n\
             domains = [\"x.test\"]\nmethods = [\"POST\"]\nbinaries = [\"sh\"]\npaths = [\"/workspace/a\"]\n\
             handles = [\"vault://gh/*\"]\ntriggers = [\"scheduled\"]\nsources = [\"workspace\"]\n\
             tainted = true\ndestination_trusted = false\n",
        )
        .unwrap();
        let r = &f.rules[0];
        assert_eq!(r.effect, RuleEffect::Ask);
        assert_eq!(r.reason.as_deref(), Some("why"));
        assert_eq!(
            (r.tainted, r.destination_trusted),
            (Some(true), Some(false))
        );
        assert_eq!(f.preset_options.disable, ["bal-net-read"]);
        assert_eq!(f.guardrails.blocked_domains, ["*.corp.example"]);
        assert_eq!(Preset::Strict.as_str(), "strict");
    }

    #[test]
    fn canon_record_covers_every_field() {
        let base = PolicyConfig::default();
        let bytes = |c: &PolicyConfig| c.canon_record().unwrap();
        let reference = bytes(&base);
        let mut variants = Vec::new();
        let mut c = base.clone();
        c.budgets.max_run_tokens += 1;
        variants.push(c);
        let mut c = base.clone();
        c.budgets.soft_run_tokens = vec![100_000, 200_000];
        variants.push(c);
        let mut c = base.clone();
        c.budgets.reserve_tokens_per_turn += 1;
        variants.push(c);
        let mut c = base.clone();
        c.budgets.max_turns_per_run += 1;
        variants.push(c);
        let mut c = base.clone();
        c.budgets.max_consecutive_tool_errors += 1;
        variants.push(c);
        let mut c = base.clone();
        c.budgets.max_cache_read_input_tokens_per_turn += 1;
        variants.push(c);
        let mut c = base.clone();
        c.budgets.max_unknown_usage_turns += 1;
        variants.push(c);
        let mut c = base.clone();
        c.trust.origins.remove("https://github.com");
        variants.push(c);
        let mut c = base.clone();
        c.trust.tool_origins.insert("https://docs.example".into());
        variants.push(c);
        let mut c = base.clone();
        c.lint.flag_binaries.insert("curl".into());
        variants.push(c);
        // An origin moved from one set to the other is a different configuration too.
        let mut c = base.clone();
        c.trust.origins.remove("https://github.com");
        c.trust.tool_origins.insert("https://github.com".into());
        variants.push(c);
        for (i, v) in variants.iter().enumerate() {
            assert_ne!(bytes(v), reference, "variant {i}");
        }
        assert_eq!(bytes(&base.clone()), reference);
    }
}
