//! `sql/bootstrap.sql` (spec 13 §4.2, verbatim): the roles and the database, created once by an administrator,
//! either executed by `daromadar init --db-admin-url` ([`run_bootstrap`]) or printed as the `psql` script of spec 10
//! §5.1 ([`render_bootstrap_script`]), which reads the passwords from their files instead of holding them.
//!
//! The renderer takes the database name (`daromadar` by default; `daromadar restore` uses its staging name),
//! checked against `^[a-z_][a-z0-9_]{0,62}$` and written as a double-quoted identifier. Passwords become literals
//! with PostgreSQL's `quote_literal` rules: single quotes doubled, and the `E''` form with doubled backslashes when a
//! backslash occurs (spec 10 §5.1). The two `CREATE ROLE` statements are issued only for roles that are missing, and
//! `CREATE DATABASE` only for a database that is missing, so a re-run, or a bootstrap on a server where the roles
//! exist already (several worktrees on one integration server), changes nothing that exists.
//!
//! Rendered statements carry passwords: [`BootstrapStatements`] never prints them in `Debug`, the connections that
//! run them log no statement text on the client side, and every error is a SQLSTATE. On the server side, the admin
//! session first turns off every setting that writes statement text to the server log ([`QUIET_SESSION`]), so a
//! failing or logged `CREATE ROLE … PASSWORD` never lands there (spec 14 INV-02). Those settings need a superuser,
//! which spec 10 §5.1 names for the bootstrap; any other administrator is refused with SQLSTATE `42501` before a
//! password is sent.

use std::path::Path;

use sqlx::Connection;

use crate::error::{
    DUPLICATE_DATABASE, DUPLICATE_OBJECT, INVALID_NAME, MigrateError, invalid, sql_err, sqlstate,
};
use crate::exports::{PgConfig, connect_one, connect_options, read_password};
use crate::grants::{quote_ident, valid_identifier};

/// `sql/bootstrap.sql`: spec 13 §4.2's statements for the default database name, with `'<generated>'` where the
/// passwords go.
pub(crate) const BOOTSTRAP_SQL: &str = include_str!("../sql/bootstrap.sql");

/// The owner role (spec 13 §4.1).
pub const OWNER_ROLE: &str = "daromadar_owner";
/// The app role (spec 13 §4.1).
pub const APP_ROLE: &str = "daromadar_app";

/// The password placeholder of [`BOOTSTRAP_SQL`]; the first one is the owner's, the second the app role's.
const PASSWORD_PLACEHOLDER: &str = "'<generated>'";
/// The database name of [`BOOTSTRAP_SQL`] as it follows the keyword `DATABASE`.
const DATABASE_TOKEN: &str = "DATABASE daromadar ";
/// The comment line that starts the part run connected to the new database.
const CONNECTED_MARKER: &str = "-- connected to database daromadar:";
/// SQLSTATE `23505`: a concurrent `CREATE ROLE` or `CREATE DATABASE` of the same name lost the race.
const UNIQUE_VIOLATION: &str = "23505";

/// Session settings run on the admin connection before anything else: they keep this session's statement text out of
/// the server log, whatever the server's configuration (`log_statement`, a failing statement under
/// `log_min_error_statement`, the duration and sampling logs). All five can only be set by a superuser (or a role
/// granted `SET` on them), so a plain administrator fails here with `42501`, before any `CREATE ROLE` is sent.
const QUIET_SESSION: [&str; 5] = [
    "SET log_statement = 'none'",
    "SET log_min_error_statement = 'panic'",
    "SET log_min_duration_statement = -1",
    "SET log_min_duration_sample = -1",
    "SET log_transaction_sample_rate = 0",
];

/// The bootstrap statements for one database name and two passwords.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct BootstrapStatements {
    /// `CREATE ROLE daromadar_owner …`, run only when the role is missing.
    pub(crate) owner_role: String,
    /// `CREATE ROLE daromadar_app …`, run only when the role is missing.
    pub(crate) app_role: String,
    /// `CREATE DATABASE … OWNER daromadar_owner`, run only when the database is missing.
    pub(crate) create_database: String,
    /// Run connected to the new database: its ACL and the app role's settings in it.
    pub(crate) in_database: Vec<String>,
}

impl std::fmt::Debug for BootstrapStatements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootstrapStatements")
            .field("owner_role", &"<redacted>")
            .field("app_role", &"<redacted>")
            .field("create_database", &self.create_database)
            .field("in_database", &self.in_database)
            .finish()
    }
}

/// PostgreSQL's `quote_literal`: single quotes doubled; with a backslash, backslashes doubled and the `E''` form.
#[must_use]
pub(crate) fn quote_literal(value: &str) -> String {
    let quoted = value.replace('\'', "''");
    if value.contains('\\') {
        format!("E'{}'", quoted.replace('\\', "\\\\"))
    } else {
        format!("'{quoted}'")
    }
}

/// The lines of [`BOOTSTRAP_SQL`]: the administrator part (two `CREATE ROLE`, one `CREATE DATABASE`) and the part
/// run in the new database, with the database name replaced by `db` (already quoted).
fn template_parts(db: &str) -> (Vec<String>, Vec<String>) {
    let mut admin = Vec::new();
    let mut in_database = Vec::new();
    let mut connected = false;
    for line in BOOTSTRAP_SQL.lines().filter(|l| !l.trim().is_empty()) {
        if line == CONNECTED_MARKER {
            connected = true;
            continue;
        }
        let line = line.replace(DATABASE_TOKEN, &format!("DATABASE {db} "));
        if connected {
            in_database.push(line);
        } else {
            admin.push(line);
        }
    }
    (admin, in_database)
}

/// Fills the password placeholders of the two `CREATE ROLE` lines.
fn with_password(line: &str, password_sql: &str) -> String {
    line.replacen(PASSWORD_PLACEHOLDER, password_sql, 1)
}

fn checked_database(db_name: &str) -> Result<String, MigrateError> {
    if valid_identifier(db_name) {
        Ok(quote_ident(db_name))
    } else {
        Err(invalid(INVALID_NAME))
    }
}

/// The executed form: spec 13 §4.2's statements for `db_name`, with the two passwords as literals.
///
/// # Errors
///
/// [`MigrateError::Sql`] with SQLSTATE `42602` when `db_name` fails the name regex.
pub(crate) fn render_bootstrap(
    db_name: &str,
    owner_password: &str,
    app_password: &str,
) -> Result<BootstrapStatements, MigrateError> {
    let db = checked_database(db_name)?;
    let (admin, in_database) = template_parts(&db);
    let [owner_role, app_role, create_database] =
        <[String; 3]>::try_from(admin).map_err(|_| MigrateError::Unavailable)?;
    Ok(BootstrapStatements {
        owner_role: with_password(&owner_role, &quote_literal(owner_password)),
        app_role: with_password(&app_role, &quote_literal(app_password)),
        create_database,
        in_database,
    })
}

/// A path as one single-quoted shell word.
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// The `psql` script of spec 10 §5.1 (the text `daromadar db bootstrap-sql` prints; until that command exists,
/// `init` prints it, spec 10 §6 step 4). It holds no password: the two `\set` lines read the password files.
///
/// # Errors
///
/// [`MigrateError::Sql`] with SQLSTATE `42602` when `db_name` fails the name regex.
pub fn render_bootstrap_script(
    db_name: &str,
    owner_password_file: &Path,
    app_password_file: &Path,
) -> Result<String, MigrateError> {
    let db = checked_database(db_name)?;
    let (admin, in_database) = template_parts(&db);
    let mut out = String::from("\\set ON_ERROR_STOP on\n");
    out.push_str(&format!(
        "\\set owner_pw `cat {}`\n",
        shell_quote(owner_password_file)
    ));
    out.push_str(&format!(
        "\\set app_pw   `cat {}`\n",
        shell_quote(app_password_file)
    ));
    for (i, line) in admin.iter().enumerate() {
        let line = match i {
            0 => with_password(line, ":'owner_pw'"),
            1 => with_password(line, ":'app_pw'"),
            _ => line.clone(),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str(&format!("\\connect {db}\n"));
    for line in &in_database {
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// Spec 13 §4.2 / spec 10 §5.1: reads the two passwords from their files (written first by `init`, spec 10 §6 step
/// 4), turns the server's statement logging off for the admin session ([`QUIET_SESSION`]), creates the missing roles
/// and the missing database as the administrator `admin`, then sets the database's ACL and the app role's settings in
/// it, connected to it as the administrator.
///
/// # Errors
///
/// [`MigrateError::Sql`] (version 0) when a statement fails (`42602` before any connection when `db_name` fails
/// the name regex; `42501` before any `CREATE ROLE` when `admin` is not a superuser); [`MigrateError::Unavailable`]
/// when a password file cannot be read or the server cannot be reached.
pub async fn run_bootstrap(
    admin: &PgConfig,
    db_name: &str,
    owner_password_file: &Path,
    app_password_file: &Path,
) -> Result<(), MigrateError> {
    checked_database(db_name)?;
    let owner_password = read_password(owner_password_file)?;
    let app_password = read_password(app_password_file)?;
    let stmts = render_bootstrap(db_name, &owner_password, &app_password)?;
    let opts = connect_options(admin)?;

    let mut conn = connect_one(admin, &opts).await?;
    let result = create_roles_and_database(&mut conn, db_name, &stmts).await;
    let _ = conn.close().await;
    result?;

    let mut conn = connect_one(admin, &opts.clone().database(db_name)).await?;
    let mut result = Ok(());
    for stmt in &stmts.in_database {
        if let Err(e) = sqlx::raw_sql(sqlx::AssertSqlSafe(stmt.clone()))
            .execute(&mut conn)
            .await
        {
            result = Err(sql_err(0, &e));
            break;
        }
    }
    let _ = conn.close().await;
    result
}

async fn create_roles_and_database(
    conn: &mut sqlx::PgConnection,
    db_name: &str,
    stmts: &BootstrapStatements,
) -> Result<(), MigrateError> {
    for setting in QUIET_SESSION {
        sqlx::raw_sql(setting)
            .execute(&mut *conn)
            .await
            .map_err(|e| sql_err(0, &e))?;
    }
    for (role, stmt) in [(OWNER_ROLE, &stmts.owner_role), (APP_ROLE, &stmts.app_role)] {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $1)",
        )
        .bind(role)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| sql_err(0, &e))?;
        if !exists {
            create_tolerating(conn, stmt, DUPLICATE_OBJECT).await?;
        }
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_database WHERE datname = $1)",
    )
    .bind(db_name)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| sql_err(0, &e))?;
    if !exists {
        create_tolerating(conn, &stmts.create_database, DUPLICATE_DATABASE).await?;
    }
    Ok(())
}

/// Runs a `CREATE` whose object another session may have created since the existence check: the duplicate's
/// SQLSTATE (or the catalogue's unique violation) means the object exists, which is the goal.
async fn create_tolerating(
    conn: &mut sqlx::PgConnection,
    stmt: &str,
    duplicate: &str,
) -> Result<(), MigrateError> {
    match sqlx::raw_sql(sqlx::AssertSqlSafe(stmt.to_owned()))
        .execute(&mut *conn)
        .await
    {
        Ok(_) => Ok(()),
        Err(e) => match sqlstate(&e) {
            Some(code) if code == duplicate || code == UNIQUE_VIOLATION => Ok(()),
            _ => Err(sql_err(0, &e)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata(name: &str) -> String {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("testdata/bootstrap")
                .join(name),
        )
        .unwrap()
    }

    fn joined(s: &BootstrapStatements) -> String {
        let mut out = format!("{}\n{}\n{}\n", s.owner_role, s.app_role, s.create_database);
        for line in &s.in_database {
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    #[test]
    fn literals_follow_quote_literal() {
        assert_eq!(quote_literal("abc"), "'abc'");
        assert_eq!(quote_literal("it's"), "'it''s'");
        assert_eq!(quote_literal(r"back\slash"), r"E'back\\slash'");
        assert_eq!(quote_literal(r"both'\"), r"E'both''\\'");
        assert_eq!(quote_literal(""), "''");
    }

    /// `sql/bootstrap.sql` is spec 13 §4.2's block byte for byte.
    #[test]
    fn bootstrap_sql_is_spec_13_verbatim() {
        let spec = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../specs/13-CONTROL-PLANE-SCHEMA.md"),
        )
        .unwrap();
        let block = spec
            .split_once("### 4.2 `sql/bootstrap.sql`")
            .and_then(|(_, rest)| rest.split_once("```sql\n"))
            .and_then(|(_, rest)| rest.split_once("```"))
            .map(|(block, _)| block)
            .unwrap();
        assert_eq!(BOOTSTRAP_SQL, block);
    }

    /// Golden: the executed statements with the quote and backslash cases of spec 10 §5.1.
    #[test]
    fn executed_statements_golden() {
        let s = render_bootstrap("daromadar", "owner'pw", r"app\pw").unwrap();
        assert_eq!(joined(&s), testdata("statements.sql"));
        let restore = render_bootstrap("daromadar_restore_20261204t000000z", "o", "a").unwrap();
        assert_eq!(joined(&restore), testdata("statements-restore.sql"));
        assert_eq!(s.in_database.len(), 6);
    }

    /// With the spec's own placeholders, the executed form is spec 13 §4.2's statement set; only the database name
    /// is written as a quoted identifier.
    #[test]
    fn statement_set_equals_spec_13() {
        let s = render_bootstrap("daromadar", "<generated>", "<generated>").unwrap();
        let unquoted = joined(&s).replace("\"daromadar\"", "daromadar");
        let spec_statements: String = BOOTSTRAP_SQL
            .lines()
            .filter(|l| *l != CONNECTED_MARKER)
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(unquoted, spec_statements);
    }

    #[test]
    fn script_golden_holds_no_password() {
        let script = render_bootstrap_script(
            "daromadar",
            Path::new("/home/o/.config/daromadar/secrets/pg-owner.pass"),
            Path::new("/home/o/it's/pg-app.pass"),
        )
        .unwrap();
        assert_eq!(script, testdata("script.psql"));
        assert!(!script.contains("<generated>"));
        assert!(script.contains("PASSWORD :'owner_pw';"));
    }

    #[test]
    fn database_names_are_checked() {
        let bad = Err(MigrateError::Sql {
            version: 0,
            sqlstate: "42602".into(),
        });
        for name in [
            "",
            "Daromadar",
            "daro madar",
            "x\"; DROP DATABASE y; --",
            "1db",
        ] {
            assert_eq!(render_bootstrap(name, "o", "a").map(|_| ()), bad, "{name}");
            assert_eq!(
                render_bootstrap_script(name, Path::new("o"), Path::new("a")).map(|_| ()),
                bad,
                "{name}"
            );
        }
    }

    #[test]
    fn debug_hides_the_passwords() {
        let s = render_bootstrap("daromadar", "owner-secret", "app-secret").unwrap();
        let shown = format!("{s:?}");
        assert!(
            !shown.contains("owner-secret") && !shown.contains("app-secret"),
            "{shown}"
        );
        assert!(shown.contains("CREATE DATABASE"));
    }
}
