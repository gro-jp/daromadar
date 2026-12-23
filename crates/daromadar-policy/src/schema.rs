//! The Cedar schema (spec 07 §3): [`SCHEMA_TEXT`], [`schema_text`] and [`load_schema`].
//!
//! The text is spec 07 §3's, byte for byte (probe PZ-07-1 parsed exactly this text with cedar-policy 4.15.0:
//! zero warnings, `ipaddr` resolves to the IP extension type). It is compiled into the binary from
//! `src/cedar/schema.cedarschema`. The dev-only action `dev_effect` (`src/cedar/dev_effect.cedarschema`) is
//! inserted before the namespace's closing brace in builds with the feature `dev-tools`, and in this crate's
//! own unit tests, so that the fast tier covers it (the release form is checked by the doctest of
//! [`schema_text`]). The policy hash covers the text that was actually compiled (spec 07 §8.4), so a dev build
//! and a release build never share a hash.

use std::sync::Arc;

use cedar_policy::Schema;

use crate::bundle::PolicyLoadError;

/// The schema of a release build: spec 07 §3's text, without the dev-only action.
pub const SCHEMA_TEXT: &str = include_str!("cedar/schema.cedarschema");

/// The dev-only action line of spec 07 §3, inserted before the namespace's closing brace.
#[cfg(any(test, feature = "dev-tools"))]
const DEV_EFFECT_LINE: &str = include_str!("cedar/dev_effect.cedarschema");

/// The schema text this build compiles: [`SCHEMA_TEXT`], plus the `dev_effect` action with the feature
/// `dev-tools` (spec 07 §3).
///
/// ```
/// let text = daromadar_policy::schema::schema_text();
/// assert_eq!(text.contains("action dev_effect"), cfg!(feature = "dev-tools"));
/// assert_eq!(text == daromadar_policy::schema::SCHEMA_TEXT, !cfg!(feature = "dev-tools"));
/// ```
pub fn schema_text() -> &'static str {
    #[cfg(any(test, feature = "dev-tools"))]
    {
        dev_schema_text()
    }
    #[cfg(not(any(test, feature = "dev-tools")))]
    {
        SCHEMA_TEXT
    }
}

/// [`SCHEMA_TEXT`] with the `dev_effect` line inserted before the last closing brace (the namespace's).
#[cfg(any(test, feature = "dev-tools"))]
fn dev_schema_text() -> &'static str {
    static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| {
        let close = SCHEMA_TEXT.rfind('}').unwrap_or(SCHEMA_TEXT.len());
        let (head, tail) = SCHEMA_TEXT.split_at(close);
        let mut text = String::with_capacity(SCHEMA_TEXT.len() + DEV_EFFECT_LINE.len());
        text.push_str(head);
        text.push_str(DEV_EFFECT_LINE);
        text.push_str(tail);
        text
    })
}

/// Parses [`schema_text`] with `Schema::from_cedarschema_str`. Any warning is an error, like a parse
/// failure: the schema is ours, so either means a build defect (spec 07 §3, §9.3: `PolicyEngine::new`
/// fails and the daemon refuses to start).
///
/// # Errors
///
/// [`PolicyLoadError::Validation`] with Cedar's diagnostic text.
pub fn load_schema() -> Result<Arc<Schema>, PolicyLoadError> {
    parse_schema(schema_text()).map(Arc::new)
}

pub(crate) fn parse_schema(text: &str) -> Result<Schema, PolicyLoadError> {
    match Schema::from_cedarschema_str(text) {
        Ok((schema, warnings)) => {
            let warnings: Vec<String> = warnings.map(|w| format!("schema: {w}")).collect();
            if warnings.is_empty() {
                Ok(schema)
            } else {
                Err(PolicyLoadError::Validation(warnings))
            }
        }
        Err(e) => Err(PolicyLoadError::Validation(vec![format!("schema: {e}")])),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::str::FromStr;

    use cedar_policy::EntityUid;

    use super::*;
    use crate::action::PolicyAction;

    /// The resource entity type of each action (spec 07 §4.2's table, §3's `appliesTo` lists).
    fn expected_resource(a: PolicyAction) -> &'static str {
        use PolicyAction::*;
        match a {
            MemoryRead | MemoryWrite => "Daromadar::MemoryScope",
            VaultList | Interact | ArtifactRead | ScheduleRead | DevEffect => {
                "Daromadar::Workspace"
            }
            HttpGet | HttpMutate | BrowserRead | BrowserInteract | EgressConnect => {
                "Daromadar::Origin"
            }
            BrowserSecretFill => "Daromadar::VaultHandle",
            WorkspaceExec => "Daromadar::Binary",
            WorkspaceRead | WorkspaceWrite => "Daromadar::Path",
            ScheduleManage => "Daromadar::Schedule",
        }
    }

    // S1: the text parses with zero warnings, every action is declared, every resource type is §4.2's.
    #[test]
    fn s1_schema_parses_without_warnings_and_matches_actions() {
        let (schema, warnings) = Schema::from_cedarschema_str(schema_text()).unwrap();
        assert_eq!(warnings.count(), 0);
        let declared: BTreeSet<String> = schema
            .actions()
            .map(|a| a.id().escaped().to_string())
            .collect();
        let expected: BTreeSet<String> = PolicyAction::ALL
            .iter()
            .map(|a| a.cedar_name().to_owned())
            .collect();
        assert_eq!(declared, expected);
        for a in PolicyAction::ALL {
            let uid =
                EntityUid::from_str(&format!("Daromadar::Action::\"{}\"", a.cedar_name())).unwrap();
            let resources: Vec<String> = schema
                .resources_for_action(&uid)
                .unwrap()
                .map(ToString::to_string)
                .collect();
            assert_eq!(resources, [expected_resource(*a)], "{a}");
            let principals: Vec<String> = schema
                .principals_for_action(&uid)
                .unwrap()
                .map(ToString::to_string)
                .collect();
            assert_eq!(principals, ["Daromadar::Run"], "{a}");
        }
    }

    // S1, release half: the release text has the sixteen release actions and no dev_effect.
    #[test]
    fn s1_release_schema_has_no_dev_effect() {
        let (schema, warnings) = Schema::from_cedarschema_str(SCHEMA_TEXT).unwrap();
        assert_eq!(warnings.count(), 0);
        assert_eq!(schema.actions().count(), 16);
        assert!(!SCHEMA_TEXT.contains("dev_effect"));
    }

    // S3: the dev line sits inside the namespace, after the last release action.
    #[test]
    fn s3_dev_effect_inserted_before_closing_brace() {
        let text = schema_text();
        assert!(text.ends_with(&format!("{DEV_EFFECT_LINE}}}\n")));
        assert_eq!(text.len(), SCHEMA_TEXT.len() + DEV_EFFECT_LINE.len());
        assert!(load_schema().is_ok());
    }

    #[test]
    fn warnings_and_parse_errors_are_load_errors() {
        assert!(matches!(
            parse_schema("namespace X { entity A = { a: Strin }; }"),
            Err(PolicyLoadError::Validation(_))
        ));
        assert!(matches!(
            parse_schema("not a schema"),
            Err(PolicyLoadError::Validation(_))
        ));
        // An entity type that shadows the ipaddr extension type draws a warning, which is refused like an
        // error.
        let shadow = "namespace X { entity ipaddr; }";
        let (_, warnings) = Schema::from_cedarschema_str(shadow).unwrap();
        assert_eq!(warnings.count(), 1);
        assert!(matches!(
            parse_schema(shadow),
            Err(PolicyLoadError::Validation(w)) if w.len() == 1 && w[0].starts_with("schema: ")
        ));
    }
}
