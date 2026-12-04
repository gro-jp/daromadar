//! PostgreSQL access for `it-setup` and `it-clean`, through the `psql` client.
//!
//! xtask has no database driver (spec 00 row 33: tooling only, no I/O crates), so it runs `psql`
//! from `PATH`. The password of the admin URL, whether written in the user information
//! (`postgres://u:pw@h/db`) or as a `password` query parameter (`?password=pw`, which libpq also
//! honours), is passed in `PGPASSWORD`, never on the command line, and every message shows the URL
//! without it. Parse errors never repeat any part of the URL.
//!
//! `it-clean` drops only what the integration harness creates (spec 11 §5.4): a database whose name
//! has exactly the shape `it_<crate>_<pid>_<n>` or, for a migrated template database,
//! `it_<crate>_tmpl_<d>` with 16 lowercase hex digits ([`is_test_database`]), that `daromadar_owner`
//! owns and that has no connected session. It never uses `DROP DATABASE … WITH (FORCE)`.

use anyhow::{Context as _, bail};

use crate::verify::exec::{Cmd, Exec, Output, SpawnError};

/// Query parameters that carry a password. `password` moves to `PGPASSWORD`; `sslpassword` (the
/// client key's passphrase) has no environment variable, so a URL with it is rejected.
const PASSWORD_PARAMS: [&str; 2] = ["password", "sslpassword"];

/// The owner test role (owns the per-test databases, runs migrations; spec 13 §4.1).
pub const OWNER_ROLE: &str = "daromadar_owner";
/// The app test role (DML only; spec 13 §4.1).
pub const APP_ROLE: &str = "daromadar_app";
/// The lowest supported PostgreSQL major version (brief §3), as `server_version_num`.
pub const MIN_SERVER_VERSION_NUM: u32 = 160_000;
/// Seconds `psql` waits for a connection.
pub const CONNECT_TIMEOUT_S: u32 = 10;

/// A parsed `postgres://` or `postgresql://` URL, split so the password can travel separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgUrl {
    scheme: String,
    user: Option<String>,
    password: Option<String>,
    /// `host:port/database?params`, everything after the user information, without any password
    /// parameter.
    rest: String,
}

impl PgUrl {
    /// Parses a connection URL. A `password` query parameter is taken out of the URL and treated
    /// like a password in the user information.
    ///
    /// # Errors
    ///
    /// When the text is not a `postgres://` or `postgresql://` URL, a percent escape is invalid, the
    /// URL holds a password both in the user information and in the query, or it has an
    /// `sslpassword` parameter. No message contains any part of the URL.
    pub fn parse(url: &str) -> anyhow::Result<Self> {
        let (scheme, after) = ["postgresql://", "postgres://"]
            .iter()
            .find_map(|s| url.strip_prefix(s).map(|rest| (*s, rest)))
            .context("expected a postgres:// or postgresql:// URL")?;
        let authority_end = after.find(['/', '?']).unwrap_or(after.len());
        let (authority, tail) = after.split_at(authority_end);
        let (userinfo, host) = match authority.rfind('@') {
            Some(at) => (Some(&authority[..at]), &authority[at + 1..]),
            None => (None, authority),
        };
        let (user, password) = match userinfo {
            None => (None, None),
            Some(info) => match info.split_once(':') {
                Some((user, password)) => (
                    Some(user.to_owned()),
                    Some(percent_decode(password, "the URL password")?),
                ),
                None => (Some(info.to_owned()), None),
            },
        };
        let (path, query) = match tail.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (tail, None),
        };
        let mut kept = Vec::new();
        let mut query_password = None;
        for pair in query.into_iter().flat_map(|q| q.split('&')) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key_text = percent_decode(key, "a URL query parameter name")?;
            match key_text.as_str() {
                "password" => {
                    if query_password.is_some() {
                        bail!("the URL has more than one `password` query parameter; use one");
                    }
                    query_password = Some(percent_decode(value, "the URL password")?);
                }
                "sslpassword" => bail!(
                    "the URL has an `sslpassword` query parameter; xtask passes only the login \
                     password (through PGPASSWORD), so use an unencrypted client key for test servers"
                ),
                _ => kept.push(pair),
            }
        }
        let password = match (password, query_password) {
            (Some(_), Some(_)) => {
                bail!("the URL has a password in both the user information and the query; use one")
            }
            (a, b) => a.or(b),
        };
        let rest = if kept.is_empty() {
            format!("{host}{path}")
        } else {
            format!("{host}{path}?{}", kept.join("&"))
        };
        Ok(Self {
            scheme: scheme.to_owned(),
            user: user.filter(|u| !u.is_empty()),
            password,
            rest,
        })
    }

    /// The URL without its password (what `psql` gets on its command line).
    pub fn without_password(&self) -> String {
        match &self.user {
            Some(user) => format!("{}{user}@{}", self.scheme, self.rest),
            None => format!("{}{}", self.scheme, self.rest),
        }
    }

    /// The URL with the password shown as `***`, for messages. As a second line of defence, any
    /// query value of a password parameter (which [`PgUrl::parse`] already removes) is masked too.
    pub fn redacted(&self) -> String {
        let shown = match (&self.user, &self.password) {
            (Some(user), Some(_)) => format!("{}{user}:***@{}", self.scheme, self.rest),
            _ => self.without_password(),
        };
        mask_password_params(&shown)
    }

    /// The decoded password, if the URL has one.
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
}

/// Replaces the value of every `password`/`sslpassword` query parameter of `url` with `***`.
fn mask_password_params(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_owned();
    };
    let pairs: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((key, _)) if PASSWORD_PARAMS.contains(&key.to_ascii_lowercase().as_str()) => {
                format!("{key}=***")
            }
            _ => pair.to_owned(),
        })
        .collect();
    format!("{base}?{}", pairs.join("&"))
}

/// Decodes `%XX` escapes (URL user information and query). `what` names the part in errors, which
/// never contain the text itself.
fn percent_decode(text: &str, what: &str) -> anyhow::Result<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text
                .get(i + 1..i + 3)
                .with_context(|| format!("truncated percent escape in {what}"))?;
            out.push(
                u8::from_str_radix(hex, 16)
                    .with_context(|| format!("invalid percent escape in {what}"))?,
            );
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).with_context(|| format!("{what} is not UTF-8 after decoding"))
}

/// The `psql` command that runs `sql` against `url` and prints unaligned, tuples-only output.
pub fn psql(url: &PgUrl, sql: &str) -> Cmd {
    let cmd = Cmd::new("psql")
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", "-A", "-t", "-d"])
        .arg(url.without_password())
        .args(["-c", sql])
        .env("PGCONNECT_TIMEOUT", CONNECT_TIMEOUT_S.to_string());
    match url.password() {
        Some(password) => cmd.secret_env("PGPASSWORD", password),
        None => cmd,
    }
}

/// Runs `sql` and returns its standard output.
///
/// # Errors
///
/// A missing `psql`, an unreachable server (psql exit 2) or a failed statement, each with a message
/// that says what to do.
pub fn query(exec: &mut dyn Exec, url: &PgUrl, sql: &str) -> anyhow::Result<String> {
    let out = run_psql(exec, url, &psql(url, sql))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        bail!(
            "psql against {} failed ({}): {}",
            url.redacted(),
            out.status,
            first_line(&out.stderr)
        )
    }
}

/// Runs a `psql` command; a missing `psql` and an unreachable server (exit 2) are errors, any other
/// exit status is returned for the caller to judge.
fn run_psql(exec: &mut dyn Exec, url: &PgUrl, cmd: &Cmd) -> anyhow::Result<Output> {
    let out = match exec.output(cmd) {
        Ok(out) => out,
        Err(SpawnError::NotFound { .. }) => bail!(
            "psql (the PostgreSQL client) is not on PATH. it-setup and it-clean use it to reach the \
             server named by DAROMADAR_IT_PG_URL. Install the PostgreSQL 16+ client tools (macOS: \
             `brew install postgresql@18` and add its bin directory to PATH; Debian/Ubuntu: `apt install \
             postgresql-client`), or unset DAROMADAR_IT_PG_URL to skip PostgreSQL"
        ),
        Err(err) => return Err(err).context("starting psql"),
    };
    if out.status.code == Some(2) {
        bail!(
            "PostgreSQL at {} is not reachable: {}. Start the server or fix DAROMADAR_IT_PG_URL; a \
             configured service that is down is an error (spec 11 §5.3)",
            url.redacted(),
            first_line(&out.stderr)
        );
    }
    Ok(out)
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no error output")
}

/// `server_version_num`, for the PostgreSQL ≥ 16 check.
pub const VERSION_SQL: &str = "SHOW server_version_num";

/// Lists which of the two test roles already exist.
pub const EXISTING_ROLES_SQL: &str = "SELECT rolname FROM pg_catalog.pg_roles \
     WHERE rolname IN ('daromadar_owner', 'daromadar_app') ORDER BY rolname";

/// Lists every `it_*` database as `name|owned|busy` (psql `-A -t` output): `owned` is `t` when
/// `daromadar_owner` owns it, `busy` is `t` when a session is connected to it. [`classify`] decides
/// what `it-clean` drops.
pub const LEFTOVER_DATABASES_SQL: &str = r"SELECT d.datname, r.rolname = 'daromadar_owner', EXISTS (SELECT 1 FROM pg_catalog.pg_stat_activity a WHERE a.datname = d.datname) FROM pg_catalog.pg_database d JOIN pg_catalog.pg_roles r ON r.oid = d.datdba WHERE d.datname LIKE 'it\_%' ORDER BY 1";

/// The password of a test role: its own name. These roles exist only on integration-test servers
/// (`DAROMADAR_IT_PG_URL`), so the test harness of M1 can derive `DAROMADAR_IT_PG_APP_URL` from
/// `DAROMADAR_IT_PG_URL` (same host, port and database; user and password `daromadar_app`) when it
/// is unset (spec 11 §5.3). Never point `DAROMADAR_IT_PG_URL` at a server holding real data.
pub fn test_role_password(role: &str) -> &str {
    role
}

/// `CREATE ROLE` for one test role, with PostgreSQL's default attributes (NOSUPERUSER NOCREATEDB
/// NOCREATEROLE NOREPLICATION NOBYPASSRLS, as spec 10 §5.1 requires of the real roles).
pub fn create_role_sql(role: &str) -> String {
    format!(
        "CREATE ROLE {role} LOGIN PASSWORD '{}'",
        test_role_password(role)
    )
}

/// True for exactly the names the integration harness creates (spec 11 §5.4):
/// `it_<crate>_<pid>_<n>`, where `<crate>` is a workspace crate's package name with `-` replaced by
/// `_` ([`crate::crates::CRATES`]), and `<pid>` and `<n>` are decimal numbers without sign or leading
/// zero; and the migrated template databases `it_<crate>_tmpl_<d>`, where `<d>` is 16 lowercase hex
/// digits of the migrations' digest. `it_reporting`, `it_analytics_2025` or `it_zaamin_pg_01_0` are
/// someone else's.
pub fn is_test_database(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("it_") else {
        return false;
    };
    crate::crates::CRATES.iter().any(|entry| {
        let prefix = format!("{}_", entry.name.replace('-', "_"));
        rest.strip_prefix(&prefix).is_some_and(|tail| {
            let numbered = tail
                .split_once('_')
                .is_some_and(|(pid, n)| is_decimal(pid) && is_decimal(n));
            let template = tail.strip_prefix("tmpl_").is_some_and(|digest| {
                digest.len() == 16
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            });
            numbered || template
        })
    })
}

/// A non-empty run of ASCII digits without a leading zero (`0` itself is allowed).
fn is_decimal(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

/// `DROP DATABASE` for one leftover test database (names are checked by [`is_test_database`]).
/// Never `WITH (FORCE)`: a session that connected meanwhile makes the drop fail, and the database
/// is left alone.
pub fn drop_database_sql(name: &str) -> String {
    format!("DROP DATABASE IF EXISTS \"{name}\"")
}

/// One `it_*` database and what `it-clean` does with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leftover {
    /// A harness database nobody uses: dropped.
    Drop(String),
    /// Left alone, with the reason.
    Keep {
        /// The database name.
        name: String,
        /// Why it is kept.
        reason: &'static str,
    },
}

/// Classifies the rows of [`LEFTOVER_DATABASES_SQL`] (`name|owned|busy`).
pub fn classify(stdout: &str) -> Vec<Leftover> {
    rows(stdout)
        .into_iter()
        .map(|row| {
            // Split from the right: the two flags never contain `|`, a foreign name might.
            let mut parts = row.rsplitn(3, '|');
            let (busy, owned, name) = (parts.next(), parts.next(), parts.next());
            let (Some(busy), Some(owned), Some(name)) = (busy, owned, name) else {
                return Leftover::Keep {
                    name: row.clone(),
                    reason: "unexpected psql output",
                };
            };
            let keep = |reason| Leftover::Keep {
                name: name.to_owned(),
                reason,
            };
            if !is_test_database(name) {
                keep("not a harness name it_<crate>_<pid>_<n> or it_<crate>_tmpl_<d>")
            } else if owned != "t" {
                keep("not owned by daromadar_owner")
            } else if busy != "f" {
                keep("in use")
            } else {
                Leftover::Drop(name.to_owned())
            }
        })
        .collect()
}

/// What a drop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropOutcome {
    /// The database is gone.
    Dropped,
    /// A session connected after the listing (SQLSTATE 55006); the database was left alone.
    InUse,
}

/// Drops one leftover test database with [`drop_database_sql`].
///
/// # Errors
///
/// As [`query`], except that "being accessed by other users" (SQLSTATE 55006) is
/// [`DropOutcome::InUse`].
pub fn drop_database(exec: &mut dyn Exec, url: &PgUrl, name: &str) -> anyhow::Result<DropOutcome> {
    // VERBOSITY=verbose makes psql print the SQLSTATE, so the check does not rely on the message
    // language alone.
    let cmd = psql(url, &drop_database_sql(name));
    let cmd = Cmd {
        args: [
            vec!["-v".to_owned(), "VERBOSITY=verbose".to_owned()],
            cmd.args.clone(),
        ]
        .concat(),
        ..cmd
    };
    let out = run_psql(exec, url, &cmd)?;
    if out.status.success() {
        Ok(DropOutcome::Dropped)
    } else if out.stderr.contains("55006") || out.stderr.contains("being accessed by other users") {
        Ok(DropOutcome::InUse)
    } else {
        bail!(
            "psql against {} failed ({}): {}",
            url.redacted(),
            out.status,
            first_line(&out.stderr)
        )
    }
}

/// Parses `SHOW server_version_num` output.
///
/// # Errors
///
/// When the output is not a number.
pub fn parse_version_num(stdout: &str) -> anyhow::Result<u32> {
    stdout
        .trim()
        .parse()
        .with_context(|| format!("unexpected server_version_num `{}`", stdout.trim()))
}

/// Non-empty output lines.
pub fn rows(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::fake::FakeExec;

    #[test]
    fn urls_are_split_and_redacted() {
        let url = PgUrl::parse("postgres://postgres:it@127.0.0.1:5432/postgres").unwrap();
        assert_eq!(url.password(), Some("it"));
        assert_eq!(
            url.without_password(),
            "postgres://postgres@127.0.0.1:5432/postgres"
        );
        assert_eq!(
            url.redacted(),
            "postgres://postgres:***@127.0.0.1:5432/postgres"
        );

        let url = PgUrl::parse("postgresql://me:p%40ss%3Aw@db/x?sslmode=disable").unwrap();
        assert_eq!(url.password(), Some("p@ss:w"));
        assert_eq!(
            url.without_password(),
            "postgresql://me@db/x?sslmode=disable"
        );

        let url = PgUrl::parse("postgres://u@[::1]:5432/postgres").unwrap();
        assert_eq!(url.password(), None);
        assert_eq!(url.redacted(), "postgres://u@[::1]:5432/postgres");

        let url = PgUrl::parse("postgres://localhost").unwrap();
        assert_eq!(url.without_password(), "postgres://localhost");

        let url = PgUrl::parse(
            "postgres://postgres@127.0.0.1:5432/postgres?password=QSECRET&sslmode=disable",
        )
        .unwrap();
        assert_eq!(url.password(), Some("QSECRET"));
        assert_eq!(
            url.without_password(),
            "postgres://postgres@127.0.0.1:5432/postgres?sslmode=disable"
        );
        assert!(!url.redacted().contains("QSECRET"), "{}", url.redacted());
        let url = PgUrl::parse("postgres://u@h/db?password=p%40ss").unwrap();
        assert_eq!(url.password(), Some("p@ss"));
        assert_eq!(url.without_password(), "postgres://u@h/db");
        let url = PgUrl::parse("postgres://h/db?sslmode=require&pass%77ord=x&application_name=a")
            .unwrap();
        assert_eq!(url.password(), Some("x"));
        assert_eq!(
            url.without_password(),
            "postgres://h/db?sslmode=require&application_name=a"
        );

        assert!(PgUrl::parse("host=localhost user=postgres").is_err());
        assert!(PgUrl::parse("postgres://u:%zz@h/db").is_err());
        assert!(PgUrl::parse("postgres://u:%4@h/db").is_err());
        assert!(PgUrl::parse("postgres://u:%ff@h/db").is_err());
    }

    #[test]
    fn password_parse_errors_never_contain_a_value() {
        for (url, secrets) in [
            ("postgres://u:UPASS@h/db?password=QPASS", ["UPASS", "QPASS"]),
            (
                "postgres://u@h/db?password=QPASS&password=QPASS2",
                ["QPASS", "QPASS2"],
            ),
            ("postgres://u@h/db?sslpassword=SPASS", ["SPASS", "SPASS"]),
            ("postgres://u@h/db?password=Q%zzPASS", ["Q%zzPASS", "PASS"]),
        ] {
            let err = format!("{:#}", PgUrl::parse(url).unwrap_err());
            for secret in secrets {
                assert!(!err.contains(secret), "{url}: {err}");
            }
        }
        let err = PgUrl::parse("postgres://u:UPASS@h/db?password=QPASS")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("both the user information and the query"),
            "{err}"
        );
        assert_eq!(
            mask_password_params("postgres://h/db?a=1&Password=x&sslpassword=y"),
            "postgres://h/db?a=1&Password=***&sslpassword=***"
        );
        assert_eq!(mask_password_params("postgres://h/db"), "postgres://h/db");
    }

    #[test]
    fn a_query_password_reaches_psql_through_the_environment_only() {
        let url = PgUrl::parse(
            "postgres://postgres@127.0.0.1:5432/postgres?password=QSECRET&sslmode=disable",
        )
        .unwrap();
        let cmd = psql(&url, "SELECT 1");
        assert!(cmd.args.iter().all(|a| !a.contains("QSECRET")));
        assert!(!cmd.display().contains("QSECRET"));
        assert!(
            cmd.env
                .contains(&("PGPASSWORD".to_owned(), "QSECRET".to_owned()))
        );
    }

    #[test]
    fn psql_gets_the_password_through_the_environment_only() {
        let url = PgUrl::parse("postgres://postgres:secretpw@127.0.0.1:5432/postgres").unwrap();
        let cmd = psql(&url, "SELECT 1");
        assert!(cmd.args.iter().all(|a| !a.contains("secretpw")));
        assert!(!cmd.display().contains("secretpw"));
        assert!(
            cmd.env
                .contains(&("PGPASSWORD".to_owned(), "secretpw".to_owned()))
        );
        assert_eq!(
            cmd.display(),
            "PGCONNECT_TIMEOUT=10 PGPASSWORD=*** psql -X -q -v ON_ERROR_STOP=1 -A -t -d \
             postgres://postgres@127.0.0.1:5432/postgres -c 'SELECT 1'"
        );
        let no_pw = psql(&PgUrl::parse("postgres://u@h/d").unwrap(), "SELECT 1");
        assert!(no_pw.env.iter().all(|(k, _)| k != "PGPASSWORD"));
    }

    #[test]
    fn query_maps_psql_failures_to_clear_messages() {
        let url = PgUrl::parse("postgres://postgres:pw@127.0.0.1:5432/postgres").unwrap();
        let mut exec = FakeExec::new();
        exec.not_found();
        let err = query(&mut exec, &url, VERSION_SQL).unwrap_err().to_string();
        assert!(
            err.contains("not on PATH") && err.contains("unset DAROMADAR_IT_PG_URL"),
            "{err}"
        );

        let mut exec = FakeExec::new();
        exec.reply(2, "", "psql: error: connection to server at \"127.0.0.1\", port 5432 failed: Connection refused\n");
        let err = query(&mut exec, &url, VERSION_SQL).unwrap_err().to_string();
        assert!(err.contains("not reachable"), "{err}");
        assert!(
            err.contains("postgres://postgres:***@127.0.0.1:5432/postgres"),
            "{err}"
        );
        assert!(!err.contains(":pw@"));

        let mut exec = FakeExec::new();
        exec.reply(1, "", "\nERROR:  permission denied to create role\n");
        let err = query(&mut exec, &url, "CREATE ROLE x")
            .unwrap_err()
            .to_string();
        assert!(err.contains("permission denied to create role"), "{err}");

        let mut exec = FakeExec::new();
        exec.reply(3, "", "");
        let err = query(&mut exec, &url, "x").unwrap_err().to_string();
        assert!(err.contains("no error output"), "{err}");

        let mut exec = FakeExec::new();
        exec.reply(0, "180007\n", "");
        assert_eq!(query(&mut exec, &url, VERSION_SQL).unwrap(), "180007\n");
    }

    #[test]
    fn sql_helpers() {
        assert_eq!(
            create_role_sql(APP_ROLE),
            "CREATE ROLE daromadar_app LOGIN PASSWORD 'daromadar_app'"
        );
        assert!(is_test_database("it_zaamin_pg_4242_0"));
        assert!(is_test_database("it_tijori_pg_8_3"));
        assert!(is_test_database("it_daromadar_store_pg_10_0"));
        assert!(is_test_database(
            "it_daromadar_store_pg_tmpl_0123456789abcdef"
        ));
        assert!(is_test_database("it_zaamin_pg_tmpl_ffffffffffffffff"));
        for foreign in [
            "it_daromadar_store_pg_tmpl_0123456789ABCDEF",
            "it_daromadar_store_pg_tmpl_0123456789abcde",
            "it_daromadar_store_pg_tmpl_0123456789abcdef0",
            "it_daromadar_store_pg_tmpl_0123456789abcdeg",
            "it_daromadar_store_pg_tmpl_",
            "it_unknowncrate_tmpl_0123456789abcdef",
            "it_",
            "it_Bad",
            "it_x\"; DROP",
            "daromadar",
            "it_reporting",
            "it_analytics_2025",
            "it_zaamin_pg_x_0",
            "it_unknowncrate_1_0",
            "it_zaamin_pg_01_0",
            "it_zaamin_pg_1_00",
            "it_zaamin_pg_1_0_extra",
            "it_zaamin_pg_1",
            "it_zaamin_pg__0",
            "it_zaamin-pg_1_0",
        ] {
            assert!(!is_test_database(foreign), "{foreign}");
        }
        assert_eq!(
            drop_database_sql("it_a_1_2"),
            "DROP DATABASE IF EXISTS \"it_a_1_2\""
        );
        assert!(!drop_database_sql("it_a_1_2").contains("FORCE"));
        assert_eq!(parse_version_num(" 160004\n").unwrap(), 160_004);
        assert!(parse_version_num("16.4").is_err());
        assert_eq!(rows("a\n\n b \n"), ["a", "b"]);
    }

    #[test]
    fn leftovers_are_classified_by_name_owner_and_sessions() {
        let got = classify(
            "it_zaamin_pg_77_0|t|f\nit_reporting|t|f\nit_zaamin_pg_78_0|f|f\n\
             it_zaamin_pg_79_0|t|t\nweird\n",
        );
        assert_eq!(
            got,
            [
                Leftover::Drop("it_zaamin_pg_77_0".to_owned()),
                Leftover::Keep {
                    name: "it_reporting".to_owned(),
                    reason: "not a harness name it_<crate>_<pid>_<n> or it_<crate>_tmpl_<d>"
                },
                Leftover::Keep {
                    name: "it_zaamin_pg_78_0".to_owned(),
                    reason: "not owned by daromadar_owner"
                },
                Leftover::Keep {
                    name: "it_zaamin_pg_79_0".to_owned(),
                    reason: "in use"
                },
                Leftover::Keep {
                    name: "weird".to_owned(),
                    reason: "unexpected psql output"
                },
            ]
        );
        assert!(LEFTOVER_DATABASES_SQL.contains("daromadar_owner"));
        assert!(LEFTOVER_DATABASES_SQL.contains("pg_stat_activity"));
    }

    #[test]
    fn a_drop_that_races_a_new_session_is_reported_as_in_use() {
        let url = PgUrl::parse("postgres://postgres:pw@127.0.0.1:5432/postgres").unwrap();
        let mut exec = FakeExec::new();
        exec.reply(0, "", "")
            .reply(
                1,
                "",
                "ERROR:  55006: database \"it_zaamin_pg_1_0\" is being accessed by other users\n",
            )
            .reply(
                1,
                "",
                "ERROR:  database \"it_zaamin_pg_1_0\" is being accessed by other users\n",
            )
            .reply(1, "", "ERROR:  permission denied\n");
        assert_eq!(
            drop_database(&mut exec, &url, "it_zaamin_pg_1_0").unwrap(),
            DropOutcome::Dropped
        );
        assert_eq!(
            drop_database(&mut exec, &url, "it_zaamin_pg_1_0").unwrap(),
            DropOutcome::InUse
        );
        assert_eq!(
            drop_database(&mut exec, &url, "it_zaamin_pg_1_0").unwrap(),
            DropOutcome::InUse
        );
        assert!(drop_database(&mut exec, &url, "it_zaamin_pg_1_0").is_err());
        assert!(
            exec.seen
                .iter()
                .all(|c| c.args.contains(&"VERBOSITY=verbose".to_owned()))
        );
        assert!(exec.lines().iter().all(|l| !l.contains("FORCE")));
    }
}
