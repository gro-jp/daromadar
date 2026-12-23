//! Compiled bundles and loaded snapshots (spec 07 §8.2 to §8.4): [`CompiledBundle`] → [`load`] →
//! [`PolicySnapshot`], and the load errors [`PolicyLoadError`].
//!
//! The `policy.toml` compiler builds a [`CompiledBundle`] (its Cedar text, the [`PolicyConfig`] and the origin
//! of every rule); [`CompiledBundle::new`] computes the policy hash, so a bundle's hash always matches its
//! content. [`load`] parses the Cedar text, maps every policy to its `@id`, validates the set strictly against
//! the schema and checks the annotations; the result is the immutable snapshot that
//! [`PolicyEngine::activate`](crate::engine::PolicyEngine::activate) makes current.
//!
//! The daemon builds the engine at boot like this (the compiler of spec 07 §6.4 produces the bundle):
//!
//! ```
//! use std::collections::BTreeMap;
//! use daromadar_policy::{CompiledBundle, PolicyConfig, PolicyEngine, PolicyState, RuleMeta, RuleOrigin, load};
//!
//! let engine = PolicyEngine::new()?;
//! let cedar = "@id(\"bal-local-read\")\npermit (principal, action == Daromadar::Action::\"interact\", resource);\n";
//! let rules = BTreeMap::from([(
//!     "bal-local-read".to_owned(),
//!     RuleMeta { origin: RuleOrigin::Preset { name: "balanced".into() } },
//! )]);
//! let bundle = CompiledBundle::new(cedar.to_owned(), PolicyConfig::default(), rules)?;
//! let hash = bundle.hash();
//! engine.activate(load(engine.schema(), bundle, 1)?);
//! assert!(matches!(&*engine.current(), PolicyState::Active(s) if s.hash() == hash));
//! # Ok::<(), daromadar_policy::PolicyLoadError>(())
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::Arc;

use cedar_policy::{Effect, PolicyId, PolicySet, Schema, ValidationMode, Validator};

use crate::config::PolicyConfig;
use crate::hash::policy_hash;
use crate::schema::schema_text;
use crate::vocab::{PolicyHash, RuleOrigin, RuleRef};

/// Why a policy could not be compiled or loaded (spec 07 §8.3). Messages contain file names, rule ids and
/// Cedar's diagnostic text, never runtime data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PolicyLoadError {
    /// `policy.toml` is not valid TOML, or has an unknown key or a wrong type.
    #[error("policy.toml: {msg} at line {line}, column {col}")]
    Toml {
        /// 1-based line.
        line: u32,
        /// 1-based column.
        col: u32,
        /// The parser's message.
        msg: String,
    },
    /// `version` is not 1.
    #[error("unsupported policy.toml version {0}")]
    Version(u32),
    /// A rule id breaks `^[a-z0-9][a-z0-9_.-]{0,63}$`.
    #[error("rule id {0:?} is invalid")]
    InvalidRuleId(String),
    /// Two rules (or two policies) share an id.
    #[error("rule id {0:?} is used more than once")]
    DuplicateRuleId(String),
    /// A rule id uses `guard-`, `bal-` or `str-`.
    #[error("rule id {0:?} uses a reserved prefix")]
    ReservedRuleId(String),
    /// A rule names an action this build does not have.
    #[error("rule {rule}: unknown action {action:?}")]
    UnknownAction {
        /// The rule id.
        rule: String,
        /// The action name as written.
        action: String,
    },
    /// A condition key cannot apply to one of the rule's actions (spec 07 §6.2).
    #[error("rule {rule}: {key} cannot apply to {action}")]
    ConditionNotApplicable {
        /// The rule id.
        rule: String,
        /// The condition key.
        key: String,
        /// The action.
        action: String,
    },
    /// A domain, path, handle or method pattern is invalid (spec 07 §6.3).
    #[error("rule {rule}: invalid {kind} pattern {pattern:?}")]
    InvalidPattern {
        /// The rule id.
        rule: String,
        /// `domain`, `path`, `handle` or `method`.
        kind: &'static str,
        /// The pattern as written.
        pattern: String,
    },
    /// An `ask` or `forbid` rule has no reason.
    #[error("rule {0}: reason is required for ask and forbid")]
    MissingReason(String),
    /// An override names an unknown rule.
    #[error("rule {rule}: override target {target:?} not found")]
    OverrideTargetMissing {
        /// The overriding rule.
        rule: String,
        /// The target as written.
        target: String,
    },
    /// An override names a rule that is not an ask rule.
    #[error("rule {rule}: override target {target:?} is not an ask rule")]
    OverrideTargetNotAsk {
        /// The overriding rule.
        rule: String,
        /// The target.
        target: String,
    },
    /// `overrides` on a rule that is not an allow rule.
    #[error("rule {0}: overrides is only valid on allow rules")]
    OverrideOnNonAllow(String),
    /// `[preset_options].disable` names a guardrail or an unknown preset rule.
    #[error("preset rule {0:?} cannot be disabled or does not exist")]
    BadDisable(String),
    /// Cedar text does not parse.
    #[error("cedar file {path}: {msg}")]
    CedarParse {
        /// The raw file's path, or [`COMPILED_TEXT_PATH`] for the generated text.
        path: String,
        /// Cedar's message.
        msg: String,
    },
    /// A policy has no `@id`.
    #[error("cedar file {path}: policy without @id")]
    MissingId {
        /// The raw file's path, or [`COMPILED_TEXT_PATH`] for the generated text.
        path: String,
    },
    /// `@ask` on a forbid.
    #[error("@ask on a forbid policy ({0})")]
    AskOnForbid(String),
    /// An annotation other than `@id`, `@ask`, `@reason`.
    #[error("unknown annotation @{key} on {rule}")]
    UnknownAnnotation {
        /// The rule id.
        rule: String,
        /// The annotation key.
        key: String,
    },
    /// A policy template (a `?principal` or `?resource` slot).
    #[error("policy templates are not supported ({0})")]
    TemplateNotAllowed(String),
    /// Strict schema validation failed, or the bundle is otherwise unusable (the messages say why).
    #[error("schema validation failed: {} error(s)", .0.len())]
    Validation(Vec<String>),
    /// `[budgets]` breaks spec 07 §12.1 (a zero limit, a soft threshold at or above the maximum, …).
    #[error("budgets: {0}")]
    Budgets(String),
    /// A `[trust]` entry is not a normalised origin.
    #[error("trust origin {0:?} is not a normalised origin")]
    TrustOrigin(String),
    /// Interim (spec 07 §6.1 "By milestone"): `preset = "strict"`, `overrides` or `cedar_files`; removed by
    /// `m4-policy`.
    #[error("{0} arrives with m4-policy")]
    UntilM4Policy(&'static str),
}

/// The `path` that load errors of the generated Cedar text name (raw files name their own path).
pub const COMPILED_TEXT_PATH: &str = "<compiled policy.toml>";

/// The longest `@ask` or `@reason` text a policy may carry (spec 07 §6.2, §8.2 step 4), in characters.
pub const MAX_ANNOTATION_CHARS: usize = 300;

/// The annotations a policy may carry (spec 07 §8.1).
const ALLOWED_ANNOTATIONS: [&str; 3] = ["id", "ask", "reason"];

/// What the compiler knows about one rule that the Cedar text does not say: where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleMeta {
    /// Guardrail, preset, `policy.toml` rule or raw file.
    pub origin: RuleOrigin,
}

/// The compiler's output (spec 07 §8.2): the generated Cedar text, the run-time configuration, the origin of
/// every rule by `@id`, and the policy hash over them (§8.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledBundle {
    hash: PolicyHash,
    cedar_text: String,
    config: PolicyConfig,
    rules: BTreeMap<String, RuleMeta>,
}

impl CompiledBundle {
    /// Wraps the compiler's output and computes its policy hash over [`schema_text`], `cedar_text`, `config`
    /// and the compiler version.
    ///
    /// # Errors
    ///
    /// [`PolicyLoadError::Validation`] when the bundle is too large for the hash encoding.
    pub fn new(
        cedar_text: String,
        config: PolicyConfig,
        rules: BTreeMap<String, RuleMeta>,
    ) -> Result<CompiledBundle, PolicyLoadError> {
        let hash = policy_hash(schema_text(), &cedar_text, &config)?;
        Ok(CompiledBundle {
            hash,
            cedar_text,
            config,
            rules,
        })
    }

    /// The policy hash (§8.4).
    pub fn hash(&self) -> PolicyHash {
        self.hash
    }

    /// The generated Cedar text (`policy show --compiled`, the `cedar_text` of the version row).
    pub fn cedar_text(&self) -> &str {
        &self.cedar_text
    }

    /// The run-time configuration.
    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }

    /// The origin of every rule, by `@id`.
    pub fn rules(&self) -> &BTreeMap<String, RuleMeta> {
        &self.rules
    }
}

/// A loaded, validated policy (spec 07 §8.2): what one evaluation reads. Built only by [`load`]; immutable.
#[derive(Clone, Debug)]
pub struct PolicySnapshot {
    hash: PolicyHash,
    version_no: u32,
    schema: Arc<Schema>,
    policies: PolicySet,
    rule_by_policy: BTreeMap<PolicyId, String>,
    rules: BTreeMap<String, RuleMeta>,
    refs: BTreeMap<String, RuleRef>,
    config: PolicyConfig,
    warnings: Vec<String>,
}

impl PolicySnapshot {
    /// The policy hash (§8.4).
    pub fn hash(&self) -> PolicyHash {
        self.hash
    }

    /// The version number of the recorded version (spec 07 §9.1).
    pub fn version_no(&self) -> u32 {
        self.version_no
    }

    /// The schema the policies were validated against.
    pub fn schema(&self) -> &Arc<Schema> {
        &self.schema
    }

    /// The Cedar policy set.
    pub fn policies(&self) -> &PolicySet {
        &self.policies
    }

    /// The origin of every rule, by `@id`.
    pub fn rules(&self) -> &BTreeMap<String, RuleMeta> {
        &self.rules
    }

    /// The run-time configuration.
    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }

    /// Cedar's strict-validation warnings; the daemon logs them and attaches them to the version record.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The `@id` of a policy of this set.
    pub fn rule_id(&self, policy: &PolicyId) -> Option<&str> {
        self.rule_by_policy.get(policy).map(String::as_str)
    }

    /// The rule with this `@id`: origin and `@reason` / `@ask` texts.
    pub fn rule_ref(&self, rule_id: &str) -> Option<&RuleRef> {
        self.refs.get(rule_id)
    }

    /// The rules of these policies, sorted by rule id and deduplicated.
    pub(crate) fn rule_refs(&self, policies: &[PolicyId]) -> Vec<RuleRef> {
        let ids: BTreeSet<&str> = policies.iter().filter_map(|p| self.rule_id(p)).collect();
        ids.into_iter()
            .filter_map(|id| self.refs.get(id).cloned())
            .collect()
    }

    /// The rule ids of the policies with this effect, sorted.
    pub(crate) fn rule_ids_of(&self, policies: &[PolicyId], effect: Effect) -> Vec<String> {
        let ids: BTreeSet<&str> = policies
            .iter()
            .filter(|p| {
                self.policies
                    .policy(p)
                    .is_some_and(|pol| pol.effect() == effect)
            })
            .filter_map(|p| self.rule_id(p))
            .collect();
        ids.into_iter().map(str::to_owned).collect()
    }

    /// The `@ask` text of a policy, if it has one.
    pub(crate) fn ask_text(&self, policy: &PolicyId) -> Option<&str> {
        self.policies.annotation(policy, "ask")
    }
}

/// Loads a compiled bundle (spec 07 §8.2): (1) parses the Cedar text as a policy set (templates are refused);
/// (2) maps every policy to its `@id` (a missing or duplicate `@id` is an error), checks that only `@id`,
/// `@ask` and `@reason` occur, that `@ask` sits only on permits, and that every rule has its origin in the
/// bundle; (3) validates the set with `ValidationMode::Strict` against `schema` (any error fails; warnings are
/// kept on the snapshot); (4) checks that every `@ask` and `@reason` is at most 300 characters.
///
/// `schema` must be the parsed [`schema_text`] of this build ([`PolicyEngine::schema`] or
/// [`load_schema`](crate::schema::load_schema)), which the bundle's hash covers.
///
/// [`PolicyEngine::schema`]: crate::engine::PolicyEngine::schema
///
/// # Errors
///
/// [`PolicyLoadError::CedarParse`], [`TemplateNotAllowed`](PolicyLoadError::TemplateNotAllowed),
/// [`MissingId`](PolicyLoadError::MissingId), [`DuplicateRuleId`](PolicyLoadError::DuplicateRuleId),
/// [`UnknownAnnotation`](PolicyLoadError::UnknownAnnotation),
/// [`AskOnForbid`](PolicyLoadError::AskOnForbid) or [`Validation`](PolicyLoadError::Validation).
pub fn load(
    schema: Arc<Schema>,
    bundle: CompiledBundle,
    version_no: u32,
) -> Result<PolicySnapshot, PolicyLoadError> {
    let CompiledBundle {
        hash,
        cedar_text,
        config,
        rules,
    } = bundle;
    // Step 1.
    let policies = PolicySet::from_str(&cedar_text).map_err(|e| PolicyLoadError::CedarParse {
        path: COMPILED_TEXT_PATH.to_owned(),
        msg: e.to_string(),
    })?;
    if let Some(t) = policies.templates().next() {
        return Err(PolicyLoadError::TemplateNotAllowed(
            t.annotation("id").unwrap_or(t.id().as_ref()).to_owned(),
        ));
    }
    // Step 2.
    let mut rule_by_policy = BTreeMap::new();
    let mut refs = BTreeMap::new();
    let mut too_long = Vec::new();
    for policy in policies.policies() {
        let Some(id) = policy.annotation("id") else {
            return Err(PolicyLoadError::MissingId {
                path: COMPILED_TEXT_PATH.to_owned(),
            });
        };
        if let Some((key, _)) = policy
            .annotations()
            .find(|(k, _)| !ALLOWED_ANNOTATIONS.contains(k))
        {
            return Err(PolicyLoadError::UnknownAnnotation {
                rule: id.to_owned(),
                key: key.to_owned(),
            });
        }
        let ask = policy.annotation("ask");
        if ask.is_some() && policy.effect() == Effect::Forbid {
            return Err(PolicyLoadError::AskOnForbid(id.to_owned()));
        }
        let reason = policy.annotation("reason");
        for (key, text) in [("ask", ask), ("reason", reason)] {
            if text.is_some_and(|t| t.chars().count() > MAX_ANNOTATION_CHARS) {
                too_long.push(format!(
                    "@{key} of rule {id} is longer than {MAX_ANNOTATION_CHARS} characters"
                ));
            }
        }
        let Some(meta) = rules.get(id) else {
            return Err(PolicyLoadError::Validation(vec![format!(
                "rule {id} has no origin in the compiled bundle"
            )]));
        };
        let rule = RuleRef {
            rule_id: id.to_owned(),
            origin: meta.origin.clone(),
            reason: reason.map(str::to_owned),
            ask: ask.map(str::to_owned),
        };
        if refs.insert(id.to_owned(), rule).is_some() {
            return Err(PolicyLoadError::DuplicateRuleId(id.to_owned()));
        }
        rule_by_policy.insert(policy.id().clone(), id.to_owned());
    }
    if let Some(stray) = rules.keys().find(|id| !refs.contains_key(*id)) {
        return Err(PolicyLoadError::Validation(vec![format!(
            "the compiled bundle lists rule {stray}, which has no policy"
        )]));
    }
    // Step 3.
    let result = Validator::new((*schema).clone()).validate(&policies, ValidationMode::Strict);
    let errors: Vec<String> = result
        .validation_errors()
        .map(ToString::to_string)
        .collect();
    if !errors.is_empty() {
        return Err(PolicyLoadError::Validation(errors));
    }
    let warnings = result
        .validation_warnings()
        .map(ToString::to_string)
        .collect();
    // Step 4.
    if !too_long.is_empty() {
        return Err(PolicyLoadError::Validation(too_long));
    }
    Ok(PolicySnapshot {
        hash,
        version_no,
        schema,
        policies,
        rule_by_policy,
        rules,
        refs,
        config,
        warnings,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::OnceLock;

    use super::*;
    use crate::schema::load_schema;

    /// The schema parsed once per test process.
    pub(crate) fn schema() -> Arc<Schema> {
        static SCHEMA: OnceLock<Arc<Schema>> = OnceLock::new();
        Arc::clone(SCHEMA.get_or_init(|| load_schema().unwrap()))
    }

    /// The origin a rule id implies by its reserved prefix; anything else is a `policy.toml` rule.
    fn origin_of(id: &str) -> RuleOrigin {
        if id.starts_with("guard-") {
            RuleOrigin::Guardrail
        } else if id.starts_with("bal-") {
            RuleOrigin::Preset {
                name: "balanced".into(),
            }
        } else if id.starts_with("str-") {
            RuleOrigin::Preset {
                name: "strict".into(),
            }
        } else {
            RuleOrigin::Toml
        }
    }

    /// The crate-internal test constructor (spec 07 Tests, placement): a snapshot from Cedar text, for policies
    /// that `policy.toml` cannot express (an erroring forbid, a raw `context.unattended` rule) and for the
    /// engine's tests until the compiler exists. Rule origins come from the id prefixes.
    pub(crate) fn snapshot_from_cedar(
        cedar: &str,
        config: PolicyConfig,
    ) -> Result<PolicySnapshot, PolicyLoadError> {
        let ids: Vec<String> = PolicySet::from_str(cedar)
            .map(|set| {
                set.policies()
                    .filter_map(|p| p.annotation("id").map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let rules = ids
            .into_iter()
            .map(|id| {
                let origin = origin_of(&id);
                (id, RuleMeta { origin })
            })
            .collect();
        load(
            schema(),
            CompiledBundle::new(cedar.to_owned(), config, rules)?,
            1,
        )
    }

    fn load_text(cedar: &str) -> Result<PolicySnapshot, PolicyLoadError> {
        snapshot_from_cedar(cedar, PolicyConfig::default())
    }

    const PERMIT: &str = "@id(\"bal-local-read\")\npermit (principal, action == Daromadar::Action::\"interact\", resource);\n";

    #[test]
    fn load_maps_ids_origins_and_annotations() {
        let text = format!(
            "{PERMIT}@id(\"guard-x\")\n@reason(\"never\")\nforbid (principal, action, resource) when {{ context has host && context.host == \"x.test\" }};\n\
             @id(\"ask-dev\")\n@ask(\"Check first\")\npermit (principal, action == Daromadar::Action::\"artifact_read\", resource);\n"
        );
        let snap = load_text(&text).unwrap();
        assert_eq!(snap.version_no(), 1);
        assert_eq!(snap.rules().len(), 3);
        assert!(snap.warnings().is_empty());
        let guard = snap.rule_ref("guard-x").unwrap();
        assert_eq!(guard.origin, RuleOrigin::Guardrail);
        assert_eq!(guard.reason.as_deref(), Some("never"));
        assert_eq!(guard.ask, None);
        let ask = snap.rule_ref("ask-dev").unwrap();
        assert_eq!(
            (ask.origin.clone(), ask.ask.as_deref()),
            (RuleOrigin::Toml, Some("Check first"))
        );
        assert_eq!(
            snap.rule_ref("bal-local-read").unwrap().origin,
            RuleOrigin::Preset {
                name: "balanced".into()
            }
        );
        let ids: Vec<&str> = snap
            .policies()
            .policies()
            .filter_map(|p| snap.rule_id(p.id()))
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(snap.config(), &PolicyConfig::default());
        assert_eq!(
            snap.schema().actions().count(),
            crate::action::PolicyAction::ALL.len()
        );
        assert_eq!(
            snap.hash(),
            CompiledBundle::new(text, PolicyConfig::default(), snap.rules().clone())
                .unwrap()
                .hash()
        );
    }

    #[test]
    fn empty_policy_set_loads() {
        let snap = load_text("").unwrap();
        assert!(snap.rules().is_empty());
    }

    #[test]
    fn parse_error_missing_id_and_duplicate_id() {
        assert!(matches!(
            load_text("permit (principal, action, resource"),
            Err(PolicyLoadError::CedarParse { path, .. }) if path == COMPILED_TEXT_PATH
        ));
        let no_id = "permit (principal, action == Daromadar::Action::\"interact\", resource);";
        assert!(matches!(
            load_text(no_id),
            Err(PolicyLoadError::MissingId { .. })
        ));
        assert_eq!(
            PolicyLoadError::MissingId {
                path: COMPILED_TEXT_PATH.into()
            }
            .to_string(),
            "cedar file <compiled policy.toml>: policy without @id"
        );
        let dup = format!("{PERMIT}{PERMIT}");
        assert!(
            matches!(load_text(&dup), Err(PolicyLoadError::DuplicateRuleId(id)) if id == "bal-local-read")
        );
    }

    #[test]
    fn annotations_templates_and_lengths_checked() {
        let unknown = "@id(\"a\")\n@note(\"x\")\npermit (principal, action == Daromadar::Action::\"interact\", resource);";
        assert!(matches!(
            load_text(unknown),
            Err(PolicyLoadError::UnknownAnnotation { rule, key }) if rule == "a" && key == "note"
        ));
        let ask_forbid = "@id(\"a\")\n@ask(\"x\")\nforbid (principal, action == Daromadar::Action::\"interact\", resource);";
        assert!(
            matches!(load_text(ask_forbid), Err(PolicyLoadError::AskOnForbid(id)) if id == "a")
        );
        let template = "@id(\"t\")\npermit (principal == ?principal, action == Daromadar::Action::\"interact\", resource);";
        assert!(
            matches!(load_text(template), Err(PolicyLoadError::TemplateNotAllowed(id)) if id == "t")
        );
        let long = format!(
            "@id(\"a\")\n@reason(\"{}\")\npermit (principal, action == Daromadar::Action::\"interact\", resource);",
            "é".repeat(MAX_ANNOTATION_CHARS + 1)
        );
        assert!(matches!(load_text(&long), Err(PolicyLoadError::Validation(v)) if v.len() == 1));
        let exact = format!(
            "@id(\"a\")\n@ask(\"{}\")\npermit (principal, action == Daromadar::Action::\"interact\", resource);",
            "é".repeat(MAX_ANNOTATION_CHARS)
        );
        assert!(load_text(&exact).is_ok());
    }

    #[test]
    fn strict_validation_fails_closed() {
        // An attribute the schema does not declare, and an ipaddr compared as a string.
        for bad in [
            "@id(\"a\")\npermit (principal, action == Daromadar::Action::\"interact\", resource) when { context.colour == \"red\" };",
            "@id(\"a\")\nforbid (principal, action, resource) when { context has ip && context.ip like \"10.*\" };",
            "@id(\"a\")\npermit (principal, action == Daromadar::Action::\"no_such_action\", resource);",
        ] {
            let err = load_text(bad).unwrap_err();
            assert!(
                matches!(&err, PolicyLoadError::Validation(v) if !v.is_empty()),
                "{bad}: {err:?}"
            );
            assert!(err.to_string().starts_with("schema validation failed: "));
        }
    }

    #[test]
    fn bundle_rules_must_match_the_policies() {
        let missing = load(
            schema(),
            CompiledBundle::new(PERMIT.into(), PolicyConfig::default(), BTreeMap::new()).unwrap(),
            1,
        );
        assert!(matches!(missing, Err(PolicyLoadError::Validation(_))));
        let mut rules = BTreeMap::new();
        rules.insert(
            "bal-local-read".to_owned(),
            RuleMeta {
                origin: RuleOrigin::Toml,
            },
        );
        rules.insert(
            "ghost".to_owned(),
            RuleMeta {
                origin: RuleOrigin::Toml,
            },
        );
        let stray = load(
            schema(),
            CompiledBundle::new(PERMIT.into(), PolicyConfig::default(), rules).unwrap(),
            1,
        );
        assert!(matches!(stray, Err(PolicyLoadError::Validation(v)) if v[0].contains("ghost")));
    }

    #[test]
    fn bundle_accessors_and_hash() {
        let rules = BTreeMap::from([(
            "bal-local-read".to_owned(),
            RuleMeta {
                origin: RuleOrigin::Toml,
            },
        )]);
        let b = CompiledBundle::new(PERMIT.into(), PolicyConfig::default(), rules.clone()).unwrap();
        assert_eq!(b.cedar_text(), PERMIT);
        assert_eq!(b.config(), &PolicyConfig::default());
        assert_eq!(b.rules(), &rules);
        assert_eq!(
            b.hash(),
            policy_hash(schema_text(), PERMIT, &PolicyConfig::default()).unwrap()
        );
        let snap = load(schema(), b, 7).unwrap();
        assert_eq!(snap.version_no(), 7);
    }
}
