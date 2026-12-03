//! `cargo xtask it-setup` and `cargo xtask it-clean`: the integration-test environment
//! (spec 11 §5.3, §5.4).
//!
//! **`it-setup`** prepares what the integration tier (`cargo nextest run --workspace --all-features
//! --profile integration --test integration`) needs, from the `DAROMADAR_IT_*` variables:
//!
//! - **PostgreSQL test roles** (M0). Connects with `DAROMADAR_IT_PG_ADMIN_URL` (falling back to
//!   `DAROMADAR_IT_PG_URL`), checks the server is PostgreSQL 16 or newer, and creates the roles
//!   `daromadar_owner` and `daromadar_app` when they are missing (`LOGIN`, default attributes,
//!   password equal to the role name; see [`pg::test_role_password`]). Existing roles are left
//!   untouched, so running it twice changes nothing.
//! - **Test databases** (M1): each test creates its own `it_<crate>_<pid>_<n>` database through
//!   the harness of spec 11 §5.4; nothing is prepared here before M1.
//! - **Model cache** (M3, `m3-nuqta-core`): with `DAROMADAR_IT_MODELS_DIR` set, fills that
//!   directory with every file of nuqta-embed's pinned manifests, each downloaded by `curl` and
//!   checked against its size and SHA-256 pin, and downloads nothing for files already in place
//!   ([`crate::models`]).
//!
//! Without `DAROMADAR_IT_PG_URL` the PostgreSQL part is skipped with a notice; with
//! `DAROMADAR_IT_REQUIRED=1` a missing variable is an error instead. A configured server that is
//! unreachable, or a missing `psql`, is always an error (spec 11 §5.3: an explicitly configured
//! service that is down is an error whatever `REQUIRED` says).
//!
//! **`it-clean`** drops leftover test databases of the integration harness (for example after a run
//! with `DAROMADAR_IT_KEEP=1` or a crashed test): only databases named exactly
//! `it_<crate>_<pid>_<n>` ([`pg::is_test_database`]), owned by `daromadar_owner` and with no
//! connected session, and never `WITH (FORCE)`. Every other `it_*` database (a foreign
//! `it_reporting`, one of another owner, one in use, or one a session reaches between the listing
//! and the drop) is listed with the reason and left alone (spec 11 §5.4). It keeps the test roles and
//! never deletes the model cache directory.
//!
//! Example (local PostgreSQL with a superuser `postgres`):
//!
//! ```sh
//! export DAROMADAR_IT_PG_URL=postgres://postgres:<password>@127.0.0.1:5432/postgres
//! cargo xtask it-setup
//! cargo nextest run --workspace --all-features --profile integration --test integration
//! cargo xtask it-clean
//! ```

use anyhow::bail;
use clap::Args;

use crate::output;
use crate::verify::exec::{EnvView, Exec, SystemExec};

pub mod pg;

use pg::{APP_ROLE, OWNER_ROLE, PgUrl};

/// The PostgreSQL URL of a role that can `CREATE DATABASE`.
pub const PG_URL: &str = "DAROMADAR_IT_PG_URL";
/// The superuser URL for role creation; unset means [`PG_URL`].
pub const PG_ADMIN_URL: &str = "DAROMADAR_IT_PG_ADMIN_URL";
/// `1` turns a missing variable into an error.
pub const REQUIRED: &str = "DAROMADAR_IT_REQUIRED";
/// The embedding-model cache directory.
pub const MODELS_DIR: &str = "DAROMADAR_IT_MODELS_DIR";

/// Arguments of `cargo xtask it-setup` (none; configuration comes from `DAROMADAR_IT_*`).
#[derive(Debug, Clone, Default, Args)]
pub struct ItSetupArgs {}

/// Arguments of `cargo xtask it-clean` (none).
#[derive(Debug, Clone, Default, Args)]
pub struct ItCleanArgs {}

/// What [`run`] does.
#[derive(Debug, Clone)]
pub enum ItTask {
    /// `cargo xtask it-setup`.
    Setup(ItSetupArgs),
    /// `cargo xtask it-clean`.
    Clean(ItCleanArgs),
}

/// Prepares or cleans the integration environment from the process environment.
///
/// # Errors
///
/// When a configured service is unreachable, `psql` is missing, or a required variable is unset.
pub fn run(task: ItTask) -> anyhow::Result<()> {
    let env = EnvView::process();
    let mut exec = SystemExec::with_env(&env);
    match task {
        ItTask::Setup(ItSetupArgs {}) => setup(&mut exec, &env),
        ItTask::Clean(ItCleanArgs {}) => clean(&mut exec, &env),
    }
}

/// The admin URL, or `None` after the skip notice. Errors when `REQUIRED=1` and unset.
fn admin_url(env: &EnvView, task: &str) -> anyhow::Result<Option<PgUrl>> {
    let Some(text) = env.get(PG_ADMIN_URL).or_else(|| env.get(PG_URL)) else {
        if env.flag(REQUIRED) {
            bail!(
                "{task}: {PG_URL} is unset and {REQUIRED}=1. Set it to the URL of a PostgreSQL role \
                 that can CREATE DATABASE, for example postgres://postgres:<password>@127.0.0.1:5432/postgres"
            );
        }
        output::notice(&format!(
            "{task}: PostgreSQL not configured ({PG_URL} unset); skipping it. Set it to the URL of a \
             role that can CREATE DATABASE to run the PostgreSQL integration tests"
        ));
        return Ok(None);
    };
    let var = if env.get(PG_ADMIN_URL).is_some() {
        PG_ADMIN_URL
    } else {
        PG_URL
    };
    let url = PgUrl::parse(&text).map_err(|err| anyhow::anyhow!("{task}: {var}: {err}"))?;
    Ok(Some(url))
}

/// `it-setup` (see the module documentation).
///
/// # Errors
///
/// As [`run`].
pub fn setup(exec: &mut dyn Exec, env: &EnvView) -> anyhow::Result<()> {
    if let Some(url) = admin_url(env, "it-setup")? {
        let version = pg::parse_version_num(&pg::query(exec, &url, pg::VERSION_SQL)?)?;
        if version < pg::MIN_SERVER_VERSION_NUM {
            bail!(
                "it-setup: PostgreSQL at {} reports server_version_num {version}; PostgreSQL 16 is the \
                 supported minimum",
                url.redacted()
            );
        }
        let existing = pg::rows(&pg::query(exec, &url, pg::EXISTING_ROLES_SQL)?);
        for role in [OWNER_ROLE, APP_ROLE] {
            if existing.iter().any(|r| r == role) {
                output::notice(&format!("it-setup: role {role} exists; left unchanged"));
            } else {
                pg::query(exec, &url, &pg::create_role_sql(role))?;
                output::notice(&format!(
                    "it-setup: created test role {role} on {} (password: the role name; test servers only)",
                    url.redacted()
                ));
            }
        }
        output::notice(
            "it-setup: test databases are created per test by the integration harness (from M1)",
        );
    }
    if let Some(dir) = env.get(MODELS_DIR) {
        crate::models::provision(exec, std::path::Path::new(&dir))?;
    }
    Ok(())
}

/// `it-clean` (see the module documentation).
///
/// # Errors
///
/// As [`run`].
pub fn clean(exec: &mut dyn Exec, env: &EnvView) -> anyhow::Result<()> {
    if let Some(url) = admin_url(env, "it-clean")? {
        let listed = pg::classify(&pg::query(exec, &url, pg::LEFTOVER_DATABASES_SQL)?);
        let (mut dropped, mut kept) = (0_usize, 0_usize);
        for leftover in &listed {
            match leftover {
                pg::Leftover::Drop(name) => match pg::drop_database(exec, &url, name)? {
                    pg::DropOutcome::Dropped => {
                        dropped += 1;
                        output::notice(&format!("it-clean: dropped {name}"));
                    }
                    pg::DropOutcome::InUse => {
                        kept += 1;
                        output::notice(&format!("it-clean: skipped {name} (in use)"));
                    }
                },
                pg::Leftover::Keep { name, reason } => {
                    kept += 1;
                    output::notice(&format!("it-clean: left {name} ({reason})"));
                }
            }
        }
        output::notice(&format!(
            "it-clean: {dropped} leftover test database(s) dropped, {kept} other it_* database(s) \
             left alone; test roles kept"
        ));
    }
    if let Some(dir) = env.get(MODELS_DIR) {
        output::notice(&format!("it-clean: model cache {dir} left in place"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::fake::FakeExec;

    const URL: &str = "postgres://postgres:it@127.0.0.1:5432/postgres";

    fn sql_of(exec: &FakeExec) -> Vec<String> {
        exec.seen
            .iter()
            .map(|cmd| {
                let at = cmd.args.iter().position(|a| a == "-c").unwrap();
                cmd.args[at + 1].clone()
            })
            .collect()
    }

    #[test]
    fn unset_pg_is_skipped_unless_required() {
        let mut exec = FakeExec::new();
        assert!(
            setup(
                &mut exec,
                &EnvView::isolated(Vec::<(String, String)>::new())
            )
            .is_ok()
        );
        assert!(
            clean(
                &mut exec,
                &EnvView::isolated(Vec::<(String, String)>::new())
            )
            .is_ok()
        );
        assert!(exec.seen.is_empty());
        let required = EnvView::isolated([(REQUIRED, "1")]);
        let err = setup(&mut exec, &required).unwrap_err().to_string();
        assert!(err.contains("DAROMADAR_IT_PG_URL is unset"), "{err}");
        assert!(clean(&mut exec, &required).is_err());
    }

    #[test]
    fn setup_creates_missing_roles_once() {
        let mut exec = FakeExec::new();
        exec.reply(0, "180007\n", "")
            .reply(0, "daromadar_app\n", "")
            .reply(0, "", "");
        setup(&mut exec, &EnvView::isolated([(PG_URL, URL)])).unwrap();
        assert_eq!(
            sql_of(&exec),
            [
                pg::VERSION_SQL.to_owned(),
                pg::EXISTING_ROLES_SQL.to_owned(),
                "CREATE ROLE daromadar_owner LOGIN PASSWORD 'daromadar_owner'".to_owned(),
            ]
        );
        // Second run: both roles exist, nothing is created.
        let mut exec = FakeExec::new();
        exec.reply(0, "160004\n", "")
            .reply(0, "daromadar_app\ndaromadar_owner\n", "");
        setup(&mut exec, &EnvView::isolated([(PG_URL, URL)])).unwrap();
        assert_eq!(exec.seen.len(), 2);
    }

    #[test]
    fn admin_url_wins_over_pg_url() {
        let mut exec = FakeExec::new();
        exec.reply(0, "180000\n", "")
            .reply(0, "daromadar_app\ndaromadar_owner\n", "");
        let env = EnvView::isolated([
            (PG_URL, "postgres://app@127.0.0.1/postgres"),
            (PG_ADMIN_URL, "postgres://admin:pw@127.0.0.1/postgres"),
        ]);
        setup(&mut exec, &env).unwrap();
        assert!(
            exec.seen[0]
                .args
                .contains(&"postgres://admin@127.0.0.1/postgres".to_owned())
        );
    }

    #[test]
    fn old_servers_and_bad_urls_are_rejected() {
        let mut exec = FakeExec::new();
        exec.reply(0, "150008\n", "");
        let err = setup(&mut exec, &EnvView::isolated([(PG_URL, URL)]))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("PostgreSQL 16 is the supported minimum"),
            "{err}"
        );
        let err = setup(
            &mut FakeExec::new(),
            &EnvView::isolated([(PG_URL, "localhost:5432")]),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("DAROMADAR_IT_PG_URL"), "{err}");
    }

    #[test]
    fn missing_psql_and_unreachable_server_are_errors() {
        let mut exec = FakeExec::new();
        exec.not_found();
        let err = setup(&mut exec, &EnvView::isolated([(PG_URL, URL)]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("psql"), "{err}");
        let mut exec = FakeExec::new();
        exec.reply(2, "", "connection refused");
        let err = setup(&mut exec, &EnvView::isolated([(PG_URL, URL)]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("not reachable"), "{err}");
    }

    #[test]
    fn setup_provisions_the_models_dir_and_clean_leaves_it() {
        let dir = crate::verify::exec::scratch_dir("it-models");
        let env = EnvView::isolated([(MODELS_DIR, dir.display().to_string())]);
        // it-setup fetches into the directory: the fake curl writes nothing, so the first pinned file
        // fails its check (crate::models covers the full flow).
        let mut exec = FakeExec::new();
        let err = format!("{:#}", setup(&mut exec, &env).unwrap_err());
        assert!(err.contains("wrote no file"), "{err}");
        assert_eq!(exec.seen.len(), 1);
        assert_eq!(exec.seen[0].program, "curl");
        // it-clean never touches it.
        std::fs::write(dir.join("keep"), b"x").unwrap();
        let mut exec = FakeExec::new();
        clean(&mut exec, &env).unwrap();
        assert!(exec.seen.is_empty() && dir.join("keep").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clean_drops_only_idle_harness_databases_of_the_owner_role() {
        let mut exec = FakeExec::new();
        exec.reply(
            0,
            "it_reporting|f|f\nit_zaamin_pg_77_0|t|f\nit_analytics_2025|t|f\nit_Weird|t|f\n\
             it_tijori_pg_8_3|t|f\nit_tijori_pg_9_3|f|f\nit_tijori_pg_10_3|t|t\n",
            "",
        );
        clean(&mut exec, &EnvView::isolated([(PG_URL, URL)])).unwrap();
        assert_eq!(
            sql_of(&exec)[1..],
            [
                "DROP DATABASE IF EXISTS \"it_zaamin_pg_77_0\"".to_owned(),
                "DROP DATABASE IF EXISTS \"it_tijori_pg_8_3\"".to_owned(),
            ]
        );
        assert!(exec.lines().iter().all(|l| !l.contains("FORCE")));
    }

    #[test]
    fn clean_skips_a_database_that_a_session_reached_meanwhile() {
        let mut exec = FakeExec::new();
        exec.reply(
            0,
            "it_reporting|t|f\nit_zaamin_pg_77_0|t|f\nit_analytics_2025|t|f\n",
            "",
        )
        .reply(
            1,
            "",
            "ERROR:  55006: database \"it_zaamin_pg_77_0\" is being accessed by other users\n",
        );
        clean(&mut exec, &EnvView::isolated([(PG_URL, URL)])).unwrap();
        assert_eq!(
            sql_of(&exec)[1..],
            ["DROP DATABASE IF EXISTS \"it_zaamin_pg_77_0\"".to_owned()]
        );
    }

    #[test]
    fn a_query_password_never_reaches_a_message() {
        let url = "postgres://postgres@127.0.0.1:5432/postgres?password=QSECRET&sslmode=disable";
        let mut exec = FakeExec::new();
        exec.reply(0, "150008\n", "");
        let err = setup(&mut exec, &EnvView::isolated([(PG_URL, url)]))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("PostgreSQL 16 is the supported minimum"),
            "{err}"
        );
        assert!(!err.contains("QSECRET"), "{err}");
        assert!(exec.lines().iter().all(|l| !l.contains("QSECRET")));
        let err = setup(
            &mut FakeExec::new(),
            &EnvView::isolated([(PG_URL, "postgres://u:UPW@h/db?password=QPW")]),
        )
        .unwrap_err()
        .to_string();
        assert!(!err.contains("UPW") && !err.contains("QPW"), "{err}");
    }

    /// Slow tier, against a real server: needs `DAROMADAR_IT_PG_URL` (a superuser) and skips
    /// without it unless `DAROMADAR_IT_REQUIRED=1` (spec 11 §5.3).
    mod slow {
        use super::*;
        use crate::verify::exec::SystemExec;

        /// `url` with its database replaced by `db`.
        fn with_database(url: &str, db: &str) -> String {
            let (base, query) = url
                .split_once('?')
                .map_or((url, None), |(b, q)| (b, Some(q)));
            let host_start = base.find("://").map_or(0, |i| i + 3);
            let path_start = base[host_start..]
                .find('/')
                .map_or(base.len(), |i| i + host_start);
            let query = query.map(|q| format!("?{q}")).unwrap_or_default();
            format!("{}/{db}{query}", &base[..path_start])
        }

        #[test]
        fn it_clean_drops_only_idle_owner_databases_and_keeps_sessions() {
            let env = EnvView::process();
            let Some(text) = env.get(PG_URL) else {
                assert!(!env.flag(REQUIRED), "{PG_URL} is unset and {REQUIRED}=1");
                return;
            };
            let url = PgUrl::parse(&text).unwrap();
            let mut exec = SystemExec::new();
            setup(&mut exec, &EnvView::isolated([(PG_URL, text.as_str())])).unwrap();
            let pid = std::process::id();
            let foreign = format!("it_reporting_{pid}");
            let busy = format!("it_zaamin_pg_{pid}_1");
            let idle = format!("it_zaamin_pg_{pid}_2");
            let sql = |s: &str| pg::query(&mut SystemExec::new(), &url, s).unwrap();
            sql(&format!("CREATE DATABASE \"{foreign}\""));
            sql(&format!("CREATE DATABASE \"{busy}\" OWNER {OWNER_ROLE}"));
            sql(&format!("CREATE DATABASE \"{idle}\" OWNER {OWNER_ROLE}"));
            // An open session on `busy`: psql reading from a pipe that stays open.
            let session_url = with_database(&url.without_password(), &busy);
            let mut session = std::process::Command::new("psql")
                .args(["-X", "-q", "-d", &session_url])
                .envs(url.password().map(|p| ("PGPASSWORD", p)))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let connected = (0..100).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(100));
                sql(&format!(
                    "SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE datname = '{busy}'"
                ))
                .trim()
                    != "0"
            });
            assert!(connected, "the session on {busy} never connected");

            clean(&mut exec, &EnvView::isolated([(PG_URL, text.as_str())])).unwrap();
            let exists = |name: &str| {
                sql(&format!(
                    "SELECT count(*) FROM pg_catalog.pg_database WHERE datname = '{name}'"
                ))
                .trim()
                    == "1"
            };
            assert!(exists(&foreign), "a foreign it_* database was dropped");
            assert!(exists(&busy), "a database in use was dropped");
            assert!(!exists(&idle), "the idle harness database was kept");
            assert!(
                session.try_wait().unwrap().is_none(),
                "the session was terminated"
            );

            drop(session.stdin.take());
            let _ = session.wait();
            sql(&format!("DROP DATABASE IF EXISTS \"{foreign}\""));
            sql(&format!("DROP DATABASE IF EXISTS \"{busy}\""));
        }
    }
}
