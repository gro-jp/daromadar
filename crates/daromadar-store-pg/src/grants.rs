//! The grant pass of spec 13 §3.4 step 6: `apply_engine_grants` (the generic engine rule of §4.3, once per engine
//! schema in use) and `apply_grants` (`sql/grants.sql`, spec 13 §4.3, verbatim). Both run as `daromadar_owner` after
//! every migration pass and are idempotent; they are the only source of `daromadar_app` privileges (no
//! `ALTER DEFAULT PRIVILEGES`, spec 10 §5.1).
//!
//! Names are checked before they are substituted: the role against `^[a-z_][a-z0-9_]{0,62}$`, the schema against
//! the four engine names. A checked role is written as a double-quoted identifier: for these names that is the
//! identifier PostgreSQL's `quote_ident` would produce, and it stays correct for a name that is also a keyword.

use sqlx::PgPool;

use crate::error::{INVALID_NAME, INVALID_SCHEMA_NAME, MigrateError, invalid, sql_err};

/// `sql/grants.sql`: spec 13 §4.3's privilege script, with `:app` where the app role goes.
pub(crate) const GRANTS_SQL: &str = include_str!("../sql/grants.sql");

/// The placeholder of the app role in [`GRANTS_SQL`].
const APP_PLACEHOLDER: &str = ":app";

/// The engine schemas the generic rule applies to (spec 13 §4.3, resolution A14).
pub(crate) const ENGINE_SCHEMAS: [&str; 4] = ["zaamin", "nuqta", "silsila", "tijori"];

/// Spec 13 §4.3's generic engine rule; `{s}` is the schema, `{app}` the quoted role.
const ENGINE_RULE: [&str; 4] = [
    "GRANT USAGE ON SCHEMA {s} TO {app}",
    "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {s} TO {app}",
    "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA {s} TO {app}",
    "REVOKE INSERT, UPDATE, DELETE ON {s}._migrations FROM {app}",
];

/// True for a role or database name of `^[a-z_][a-z0-9_]{0,62}$` (spec 13 §3.3, §4.2).
#[must_use]
pub(crate) fn valid_identifier(name: &str) -> bool {
    let bytes = name.as_bytes();
    match bytes.split_first() {
        Some((first, rest)) => {
            (first.is_ascii_lowercase() || *first == b'_')
                && rest.len() <= 62
                && rest
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
        }
        None => false,
    }
}

/// A double-quoted SQL identifier (embedded quotes doubled; checked names contain none).
pub(crate) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The checked, quoted role, or `42602` without touching the database.
fn checked_role(app_role: &str) -> Result<String, MigrateError> {
    if valid_identifier(app_role) {
        Ok(quote_ident(app_role))
    } else {
        Err(invalid(INVALID_NAME))
    }
}

/// [`GRANTS_SQL`] with every `:app` replaced by the quoted `app_role`.
///
/// # Errors
///
/// [`MigrateError::Sql`] with SQLSTATE `42602` when `app_role` fails the role regex.
pub(crate) fn render_grants(app_role: &str) -> Result<String, MigrateError> {
    let role = checked_role(app_role)?;
    Ok(GRANTS_SQL.replace(APP_PLACEHOLDER, &role))
}

/// The four statements of the generic engine rule for `schema`.
///
/// # Errors
///
/// [`MigrateError::Sql`] with SQLSTATE `3F000` when `schema` is not one of [`ENGINE_SCHEMAS`], `42602` when
/// `app_role` fails the role regex.
pub(crate) fn render_engine_grants(
    schema: &str,
    app_role: &str,
) -> Result<Vec<String>, MigrateError> {
    if !ENGINE_SCHEMAS.contains(&schema) {
        return Err(invalid(INVALID_SCHEMA_NAME));
    }
    let role = checked_role(app_role)?;
    Ok(ENGINE_RULE
        .iter()
        .map(|stmt| stmt.replace("{s}", schema).replace("{app}", &role))
        .collect())
}

/// Runs `sql/grants.sql` for `app_role` as the owner, in one transaction (spec 13 §3.3, §4.3). It names every table
/// of the nine migrations, so it runs on a fully migrated schema.
///
/// # Errors
///
/// As [`render_grants`]; [`MigrateError::Sql`] (version 0) when a statement fails, [`MigrateError::Unavailable`]
/// when the server cannot be reached. Nothing is granted then.
pub async fn apply_grants(owner: &PgPool, app_role: &str) -> Result<(), MigrateError> {
    let script = render_grants(app_role)?;
    run_in_transaction(owner, &script).await
}

/// Spec 13 §4.3's generic engine rule for one engine schema (`zaamin`, `nuqta`, `silsila`, `tijori`), as the owner,
/// in one transaction (spec 13 §3.4 step 6, spec 10 §5.2 row 6).
///
/// # Errors
///
/// As [`render_engine_grants`]; [`MigrateError::Sql`] (version 0) when a statement fails (for example `3F000` when
/// the schema was not migrated), [`MigrateError::Unavailable`] when the server cannot be reached.
pub async fn apply_engine_grants(
    owner: &PgPool,
    schema: &str,
    app_role: &str,
) -> Result<(), MigrateError> {
    let script = render_engine_grants(schema, app_role)?.join(";\n");
    run_in_transaction(owner, &script).await
}

async fn run_in_transaction(owner: &PgPool, script: &str) -> Result<(), MigrateError> {
    let mut tx = owner.begin().await.map_err(|e| sql_err(0, &e))?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(script.to_owned()))
        .execute(&mut *tx)
        .await
        .map_err(|e| sql_err(0, &e))?;
    tx.commit().await.map_err(|e| sql_err(0, &e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_rule() {
        for ok in [
            "daromadar_app",
            "_x",
            "a",
            "a1_",
            &format!("a{}", "b".repeat(62)),
        ] {
            assert!(valid_identifier(ok), "{ok}");
        }
        for bad in [
            "",
            "1a",
            "A",
            "daromadar-app",
            "app role",
            "app\"; DROP ROLE x; --",
            "é",
            &format!("a{}", "b".repeat(63)),
        ] {
            assert!(!valid_identifier(bad), "{bad}");
        }
        assert_eq!(quote_ident("daromadar_app"), "\"daromadar_app\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn grants_render_every_placeholder() {
        let sql = render_grants("daromadar_app").unwrap();
        assert!(!sql.contains(APP_PLACEHOLDER));
        assert_eq!(GRANTS_SQL.matches(APP_PLACEHOLDER).count(), 18);
        assert_eq!(sql.matches("\"daromadar_app\"").count(), 18);
        assert!(sql.contains("GRANT USAGE ON SCHEMA daromadar TO \"daromadar_app\";"));
        assert!(sql.contains("REVOKE ALL ON SCHEMA daromadar FROM PUBLIC;"));
        assert_eq!(
            render_grants("Bad-Role"),
            Err(MigrateError::Sql {
                version: 0,
                sqlstate: "42602".into()
            })
        );
    }

    /// `sql/grants.sql` is spec 13 §4.3's block byte for byte.
    #[test]
    fn grants_sql_is_spec_13_verbatim() {
        let spec = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../specs/13-CONTROL-PLANE-SCHEMA.md"),
        )
        .unwrap();
        let section = spec
            .split_once("### 4.3 `sql/grants.sql`")
            .map(|(_, rest)| rest)
            .unwrap();
        let block = section
            .split_once("```sql\n")
            .and_then(|(_, rest)| rest.split_once("```"))
            .map(|(block, _)| block)
            .unwrap();
        assert_eq!(GRANTS_SQL, block);
        // The engine rule is the second block of the same section.
        let engine = section
            .split_once("Engine schemas (generic engine rule")
            .and_then(|(_, rest)| rest.split_once("```sql\n"))
            .and_then(|(_, rest)| rest.split_once("```"))
            .map(|(block, _)| block)
            .unwrap();
        let ours: String = ENGINE_RULE
            .iter()
            .map(|s| format!("{};\n", s.replace("{s}", "s").replace("{app}", ":app")))
            .collect();
        assert_eq!(ours, engine);
    }

    #[test]
    fn engine_rule_renders_for_engine_schemas_only() {
        assert_eq!(
            render_engine_grants("zaamin", "daromadar_app").unwrap(),
            vec![
                "GRANT USAGE ON SCHEMA zaamin TO \"daromadar_app\"",
                "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zaamin TO \"daromadar_app\"",
                "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zaamin TO \"daromadar_app\"",
                "REVOKE INSERT, UPDATE, DELETE ON zaamin._migrations FROM \"daromadar_app\"",
            ]
        );
        for schema in ENGINE_SCHEMAS {
            assert!(render_engine_grants(schema, "daromadar_app").is_ok());
        }
        for bad in ["daromadar", "public", "zaamin; DROP", "ZAAMIN", ""] {
            assert_eq!(
                render_engine_grants(bad, "daromadar_app"),
                Err(MigrateError::Sql {
                    version: 0,
                    sqlstate: "3F000".into()
                }),
                "{bad}"
            );
        }
        assert_eq!(
            render_engine_grants("zaamin", "x y"),
            Err(MigrateError::Sql {
                version: 0,
                sqlstate: "42602".into()
            })
        );
    }
}
