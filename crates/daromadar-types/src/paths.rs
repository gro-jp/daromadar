//! The one directory resolver for daromadar: `paths::resolve(os, &env)` (spec 00 §11.6, spec 10 §9.1).
//!
//! The CLI and the daemon both call [`resolve`]; there is no second resolver and no `dirs` /
//! `directories` crate. The environment is read only through an injected [`EnvSource`]
//! ([`crate::system::env::ProcessEnv`] in production, [`MapEnv`] in tests).
//!
//! Defaults:
//!
//! | | macOS | Linux |
//! |---|---|---|
//! | config | `$HOME/Library/Application Support/daromadar` | `$XDG_CONFIG_HOME/daromadar` (default `$HOME/.config/daromadar`) |
//! | data | same as config | `$XDG_DATA_HOME/daromadar` (default `$HOME/.local/share/daromadar`) |
//! | state | same as data | `$XDG_STATE_HOME/daromadar` (default `$HOME/.local/state/daromadar`) |
//! | logs | `$HOME/Library/Logs/daromadar` | `<state>/logs` |
//!
//! Overrides, highest precedence first: `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`,
//! `DAROMADAR_LOG_DIR` replace that one directory; `DAROMADAR_HOME` sets config, data and state
//! to itself and logs to `$DAROMADAR_HOME/logs`. On macOS `state` follows `data`; on Linux it stays
//! on its own default, except that when `HOME` is unset and `DAROMADAR_LOG_DIR` is given (the
//! rendered systemd unit's environment, spec 10 §7.2) `state` falls back to `data` instead of
//! failing with [`PathsError::NoHome`]. Relative or empty `XDG_*` values are ignored; a daromadar
//! override that is not an absolute path is an error ([`PathsError::RelativePath`]), never
//! silently ignored, and a relative `HOME` stays an error too.
//!
//! ```
//! use daromadar_types::paths::{self, MapEnv, Os};
//! let env = MapEnv::new().with("HOME", "/home/ada").with("XDG_CONFIG_HOME", "/cfg");
//! let dirs = paths::resolve(Os::Linux, &env)?;
//! assert_eq!(dirs.config.to_str(), Some("/cfg/daromadar"));
//! assert_eq!(dirs.data.to_str(), Some("/home/ada/.local/share/daromadar"));
//! assert_eq!(dirs.logs.to_str(), Some("/home/ada/.local/state/daromadar/logs"));
//! assert_eq!(dirs.policy_file().to_str(), Some("/cfg/daromadar/policy.toml"));
//! # Ok::<(), daromadar_types::paths::PathsError>(())
//! ```

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::provider::ProviderId;

/// `HOME`: the user's home directory.
pub const HOME: &str = "HOME";
/// `XDG_CONFIG_HOME` (Linux).
pub const XDG_CONFIG_HOME: &str = "XDG_CONFIG_HOME";
/// `XDG_DATA_HOME` (Linux).
pub const XDG_DATA_HOME: &str = "XDG_DATA_HOME";
/// `XDG_STATE_HOME` (Linux).
pub const XDG_STATE_HOME: &str = "XDG_STATE_HOME";
/// Replaces the config directory.
pub const DAROMADAR_CONFIG_DIR: &str = "DAROMADAR_CONFIG_DIR";
/// Replaces the data directory (and, on macOS, the state directory).
pub const DAROMADAR_DATA_DIR: &str = "DAROMADAR_DATA_DIR";
/// Replaces the log directory.
pub const DAROMADAR_LOG_DIR: &str = "DAROMADAR_LOG_DIR";
/// Puts config, data and state at this path and logs at `<it>/logs` (tests, second profiles).
pub const DAROMADAR_HOME: &str = "DAROMADAR_HOME";

/// The application directory name under the platform base directories.
pub const APP_DIR: &str = "daromadar";

/// The operating systems daromadar supports (spec 10 §1).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Os {
    /// macOS.
    MacOs,
    /// Linux.
    Linux,
}

impl Os {
    /// The OS this binary was built for; `None` on an unsupported target.
    pub const fn current() -> Option<Os> {
        if cfg!(target_os = "macos") {
            Some(Os::MacOs)
        } else if cfg!(target_os = "linux") {
            Some(Os::Linux)
        } else {
            None
        }
    }
}

/// Read access to environment variables.
pub trait EnvSource {
    /// The value of `key`, if set.
    fn get(&self, key: &str) -> Option<OsString>;
}

/// An in-memory [`EnvSource`] for tests and for callers that already hold the values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapEnv {
    vars: BTreeMap<String, OsString>,
}

impl MapEnv {
    /// An empty environment.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `self` with `key` set to `value`.
    pub fn with(mut self, key: impl Into<String>, value: impl Into<OsString>) -> Self {
        self.set(key, value);
        self
    }

    /// Sets `key` to `value`.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<OsString>) {
        self.vars.insert(key.into(), value.into());
    }
}

impl<K: Into<String>, V: Into<OsString>> FromIterator<(K, V)> for MapEnv {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut env = MapEnv::new();
        for (k, v) in iter {
            env.set(k, v);
        }
        env
    }
}

impl EnvSource for MapEnv {
    fn get(&self, key: &str) -> Option<OsString> {
        self.vars.get(key).cloned()
    }
}

/// The resolved daromadar directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    /// `daromadar.toml`, `policy.toml`, `routing.toml`, `skills/`.
    pub config: PathBuf,
    /// Stores, providers, artifacts, models, checkpoints, per-turn scratch, `local-api.token`.
    pub data: PathBuf,
    /// Runtime state.
    pub state: PathBuf,
    /// Log files.
    pub logs: PathBuf,
}

impl Dirs {
    /// `<config>/daromadar.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.config.join("daromadar.toml")
    }

    /// `<config>/policy.toml`.
    pub fn policy_file(&self) -> PathBuf {
        self.config.join("policy.toml")
    }

    /// `<config>/routing.toml`.
    pub fn routing_file(&self) -> PathBuf {
        self.config.join("routing.toml")
    }

    /// `<config>/skills`.
    pub fn skills_dir(&self) -> PathBuf {
        self.config.join("skills")
    }

    /// `<data>/providers/<id>`: the vendor CLI profile root of `claude`, `codex` or `agy`
    /// (spec 05 §4.1). `None` for an `api:<name>` provider, which has no profile directory (its
    /// `profile_dir` column is NULL, spec 05).
    ///
    /// The argument is a validated [`ProviderId`], not free text, so the result is always exactly
    /// one normal component below `<data>/providers`: an absolute path, `..` or a `/` cannot reach
    /// this helper because none of them parses as a provider id.
    ///
    /// ```
    /// use daromadar_types::paths::{self, MapEnv, Os};
    /// use daromadar_types::ProviderId;
    /// let dirs = paths::resolve(Os::Linux, &MapEnv::new().with("DAROMADAR_HOME", "/d"))?;
    /// let codex = dirs.provider_dir(&ProviderId::codex());
    /// assert_eq!(codex.as_deref().and_then(|p| p.to_str()), Some("/d/providers/codex"));
    /// assert_eq!(dirs.provider_dir(&ProviderId::api("ollama").unwrap()), None);
    /// for bad in ["/etc", "../x", "claude/config"] {
    ///     assert!(ProviderId::parse(bad).is_err());
    /// }
    /// # Ok::<(), daromadar_types::paths::PathsError>(())
    /// ```
    pub fn provider_dir(&self, id: &ProviderId) -> Option<PathBuf> {
        (!id.is_api()).then(|| self.data.join("providers").join(id.as_str()))
    }

    /// `<data>/artifacts`.
    pub fn artifacts_dir(&self) -> PathBuf {
        self.data.join("artifacts")
    }

    /// `<data>/models`.
    pub fn models_dir(&self) -> PathBuf {
        self.data.join("models")
    }

    /// `<data>/checkpoints` (files inside are mode 0600).
    pub fn checkpoints_dir(&self) -> PathBuf {
        self.data.join("checkpoints")
    }

    /// `<data>/run` (per-turn scratch).
    pub fn run_dir(&self) -> PathBuf {
        self.data.join("run")
    }

    /// `<data>/local-api.token` (mode 0600).
    pub fn local_api_token_file(&self) -> PathBuf {
        self.data.join("local-api.token")
    }
}

/// Why the directories could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PathsError {
    /// A default directory is needed but `HOME` is unset or empty.
    #[error(
        "HOME is not set, so the default directories cannot be found; set HOME or DAROMADAR_HOME"
    )]
    NoHome,
    /// An override (or `HOME`) is not an absolute path.
    #[error("{var} must be an absolute path")]
    RelativePath {
        /// The variable with the bad value.
        var: &'static str,
    },
}

/// Resolves the daromadar directories for `os` from `env` (spec 00 §11.6).
pub fn resolve(os: Os, env: &dyn EnvSource) -> Result<Dirs, PathsError> {
    let config_dir = override_dir(env, DAROMADAR_CONFIG_DIR)?;
    let data_dir = override_dir(env, DAROMADAR_DATA_DIR)?;
    let log_dir = override_dir(env, DAROMADAR_LOG_DIR)?;
    let app_home = override_dir(env, DAROMADAR_HOME)?;
    let level =
        |specific: &Option<PathBuf>, default: &dyn Fn() -> Result<PathBuf, PathsError>| match (
            specific, &app_home,
        ) {
            (Some(dir), _) | (None, Some(dir)) => Ok(dir.clone()),
            (None, None) => default(),
        };
    match os {
        Os::MacOs => {
            let support =
                || home(env).map(|h| h.join("Library").join("Application Support").join(APP_DIR));
            let config = level(&config_dir, &support)?;
            let data = level(&data_dir, &support)?;
            let logs = match (&log_dir, &app_home) {
                (Some(dir), _) => dir.clone(),
                (None, Some(dir)) => dir.join("logs"),
                (None, None) => home(env)?.join("Library").join("Logs").join(APP_DIR),
            };
            Ok(Dirs {
                config,
                state: data.clone(),
                data,
                logs,
            })
        }
        Os::Linux => {
            let config = level(&config_dir, &|| xdg(env, XDG_CONFIG_HOME, &[".config"]))?;
            let data = level(&data_dir, &|| xdg(env, XDG_DATA_HOME, &[".local", "share"]))?;
            // `state` only matters for `logs` when no log override is given; with one, a missing
            // HOME is not fatal and `state` falls back to `data` (spec 10 §7.2 unit environment).
            let state = match level(&None, &|| xdg(env, XDG_STATE_HOME, &[".local", "state"])) {
                Ok(state) => state,
                Err(PathsError::NoHome) if log_dir.is_some() => data.clone(),
                Err(e) => return Err(e),
            };
            let logs = match &log_dir {
                Some(dir) => dir.clone(),
                None => state.join("logs"),
            };
            Ok(Dirs {
                config,
                data,
                state,
                logs,
            })
        }
    }
}

/// A daromadar override: `None` if unset, the path if absolute, an error otherwise (an empty
/// value is not absolute either).
fn override_dir(env: &dyn EnvSource, var: &'static str) -> Result<Option<PathBuf>, PathsError> {
    match env.get(var) {
        None => Ok(None),
        Some(value) => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                Ok(Some(path))
            } else {
                Err(PathsError::RelativePath { var })
            }
        }
    }
}

fn home(env: &dyn EnvSource) -> Result<PathBuf, PathsError> {
    match env.get(HOME) {
        Some(value) if !value.is_empty() => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                Ok(path)
            } else {
                Err(PathsError::RelativePath { var: HOME })
            }
        }
        _ => Err(PathsError::NoHome),
    }
}

/// `$<var>/daromadar` when `<var>` is an absolute path, else `$HOME/<default>/daromadar`.
fn xdg(env: &dyn EnvSource, var: &str, default: &[&str]) -> Result<PathBuf, PathsError> {
    if let Some(value) = env.get(var) {
        let base = Path::new(&value);
        if base.is_absolute() {
            return Ok(base.join(APP_DIR));
        }
    }
    let mut path = home(env)?;
    for part in default {
        path.push(part);
    }
    path.push(APP_DIR);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn env(pairs: &[(&str, &str)]) -> MapEnv {
        pairs.iter().map(|(k, v)| (*k, *v)).collect()
    }

    #[test]
    fn macos_defaults() {
        let dirs = resolve(Os::MacOs, &env(&[("HOME", "/Users/u")])).unwrap();
        let support = p("/Users/u/Library/Application Support/daromadar");
        assert_eq!(dirs.config, support);
        assert_eq!(dirs.data, support);
        assert_eq!(dirs.state, support);
        assert_eq!(dirs.logs, p("/Users/u/Library/Logs/daromadar"));
    }

    #[test]
    fn linux_defaults() {
        let dirs = resolve(Os::Linux, &env(&[("HOME", "/home/u")])).unwrap();
        assert_eq!(dirs.config, p("/home/u/.config/daromadar"));
        assert_eq!(dirs.data, p("/home/u/.local/share/daromadar"));
        assert_eq!(dirs.state, p("/home/u/.local/state/daromadar"));
        assert_eq!(dirs.logs, p("/home/u/.local/state/daromadar/logs"));
    }

    #[test]
    fn linux_xdg_overrides() {
        let dirs = resolve(
            Os::Linux,
            &env(&[
                ("HOME", "/home/u"),
                ("XDG_CONFIG_HOME", "/x/c"),
                ("XDG_DATA_HOME", "/x/d"),
                ("XDG_STATE_HOME", "/x/s"),
            ]),
        )
        .unwrap();
        assert_eq!(dirs.config, p("/x/c/daromadar"));
        assert_eq!(dirs.data, p("/x/d/daromadar"));
        assert_eq!(dirs.state, p("/x/s/daromadar"));
        assert_eq!(dirs.logs, p("/x/s/daromadar/logs"));
    }

    #[test]
    fn relative_or_empty_xdg_ignored() {
        let dirs = resolve(
            Os::Linux,
            &env(&[
                ("HOME", "/home/u"),
                ("XDG_CONFIG_HOME", "rel/c"),
                ("XDG_DATA_HOME", ""),
                ("XDG_STATE_HOME", "./s"),
            ]),
        )
        .unwrap();
        assert_eq!(
            dirs,
            resolve(Os::Linux, &env(&[("HOME", "/home/u")])).unwrap()
        );
    }

    #[test]
    fn daromadar_home() {
        for os in [Os::MacOs, Os::Linux] {
            let dirs = resolve(os, &env(&[("DAROMADAR_HOME", "/srv/d")])).unwrap();
            assert_eq!(dirs.config, p("/srv/d"), "{os:?}");
            assert_eq!(dirs.data, p("/srv/d"));
            assert_eq!(dirs.state, p("/srv/d"));
            assert_eq!(dirs.logs, p("/srv/d/logs"));
        }
    }

    #[test]
    fn per_directory_overrides_win_over_daromadar_home() {
        let e = env(&[
            ("DAROMADAR_HOME", "/srv/d"),
            ("DAROMADAR_CONFIG_DIR", "/etc/dm"),
            ("DAROMADAR_DATA_DIR", "/var/lib/dm"),
            ("DAROMADAR_LOG_DIR", "/var/log/dm"),
        ]);
        let mac = resolve(Os::MacOs, &e).unwrap();
        assert_eq!(mac.config, p("/etc/dm"));
        assert_eq!(mac.data, p("/var/lib/dm"));
        assert_eq!(mac.state, p("/var/lib/dm"), "macOS state follows data");
        assert_eq!(mac.logs, p("/var/log/dm"));
        let linux = resolve(Os::Linux, &e).unwrap();
        assert_eq!(linux.config, p("/etc/dm"));
        assert_eq!(linux.data, p("/var/lib/dm"));
        assert_eq!(linux.state, p("/srv/d"), "Linux state keeps its own level");
        assert_eq!(linux.logs, p("/var/log/dm"));
    }

    #[test]
    fn data_dir_only() {
        let e = env(&[("HOME", "/h"), ("DAROMADAR_DATA_DIR", "/data")]);
        let mac = resolve(Os::MacOs, &e).unwrap();
        assert_eq!(mac.state, p("/data"));
        assert_eq!(mac.config, p("/h/Library/Application Support/daromadar"));
        let linux = resolve(Os::Linux, &e).unwrap();
        assert_eq!(linux.data, p("/data"));
        assert_eq!(linux.state, p("/h/.local/state/daromadar"));
    }

    #[test]
    fn relative_override_is_an_error() {
        for var in [
            DAROMADAR_CONFIG_DIR,
            DAROMADAR_DATA_DIR,
            DAROMADAR_LOG_DIR,
            DAROMADAR_HOME,
        ] {
            for value in ["rel/dir", ""] {
                let e = env(&[("HOME", "/h"), (var, value)]);
                assert_eq!(
                    resolve(Os::Linux, &e),
                    Err(PathsError::RelativePath { var })
                );
            }
        }
        assert_eq!(
            PathsError::RelativePath {
                var: DAROMADAR_HOME
            }
            .to_string(),
            "DAROMADAR_HOME must be an absolute path"
        );
    }

    #[test]
    fn missing_home() {
        for os in [Os::MacOs, Os::Linux] {
            assert_eq!(resolve(os, &MapEnv::new()), Err(PathsError::NoHome));
            assert_eq!(resolve(os, &env(&[("HOME", "")])), Err(PathsError::NoHome));
            assert_eq!(
                resolve(os, &env(&[("HOME", "home")])),
                Err(PathsError::RelativePath { var: HOME })
            );
        }
        // macOS logs need HOME even when config and data are overridden
        let e = env(&[("DAROMADAR_CONFIG_DIR", "/c"), ("DAROMADAR_DATA_DIR", "/d")]);
        assert_eq!(resolve(Os::MacOs, &e), Err(PathsError::NoHome));
        // with every directory overridden HOME is not needed
        let e = env(&[
            ("DAROMADAR_CONFIG_DIR", "/c"),
            ("DAROMADAR_DATA_DIR", "/d"),
            ("DAROMADAR_LOG_DIR", "/l"),
        ]);
        assert!(resolve(Os::MacOs, &e).is_ok());
        let linux = resolve(Os::Linux, &e).unwrap();
        assert_eq!(linux.logs, p("/l"));
        assert_eq!(
            linux.state,
            p("/d"),
            "Linux state falls back to data without HOME"
        );
        assert!(PathsError::NoHome.to_string().contains("DAROMADAR_HOME"));
    }

    /// Spec 10 §7.2: the rendered unit's environment alone resolves on both OSes.
    #[test]
    fn linux_unit_env_alone() {
        let e = env(&[
            ("PATH", "/usr/bin:/bin"),
            ("DAROMADAR_CONFIG_DIR", "/etc/daromadar"),
            ("DAROMADAR_DATA_DIR", "/var/lib/daromadar"),
            ("DAROMADAR_LOG_DIR", "/var/log/daromadar"),
        ]);
        for os in [Os::MacOs, Os::Linux] {
            let dirs = resolve(os, &e).unwrap();
            assert_eq!(dirs.config, p("/etc/daromadar"), "{os:?}");
            assert_eq!(dirs.data, p("/var/lib/daromadar"), "{os:?}");
            assert_eq!(dirs.logs, p("/var/log/daromadar"), "{os:?}");
            assert_eq!(dirs.state, p("/var/lib/daromadar"), "{os:?}");
        }
    }

    #[test]
    fn linux_state_fallback_is_narrow() {
        // no log override: the default log dir needs state, so a missing HOME is still an error
        let e = env(&[("DAROMADAR_CONFIG_DIR", "/c"), ("DAROMADAR_DATA_DIR", "/d")]);
        assert_eq!(resolve(Os::Linux, &e), Err(PathsError::NoHome));
        // a relative HOME is still reported, even with every directory overridden
        let e = env(&[
            ("HOME", "home"),
            ("DAROMADAR_CONFIG_DIR", "/c"),
            ("DAROMADAR_DATA_DIR", "/d"),
            ("DAROMADAR_LOG_DIR", "/l"),
        ]);
        assert_eq!(
            resolve(Os::Linux, &e),
            Err(PathsError::RelativePath { var: HOME })
        );
        // with HOME present, Linux state keeps its own default even when logs are overridden
        let e = env(&[
            ("HOME", "/h"),
            ("DAROMADAR_DATA_DIR", "/d"),
            ("DAROMADAR_LOG_DIR", "/l"),
        ]);
        let linux = resolve(Os::Linux, &e).unwrap();
        assert_eq!(linux.state, p("/h/.local/state/daromadar"));
        assert_eq!(linux.logs, p("/l"));
    }

    #[test]
    fn file_helpers() {
        let dirs = resolve(Os::Linux, &env(&[("DAROMADAR_HOME", "/d")])).unwrap();
        assert_eq!(dirs.config_file(), p("/d/daromadar.toml"));
        assert_eq!(dirs.policy_file(), p("/d/policy.toml"));
        assert_eq!(dirs.routing_file(), p("/d/routing.toml"));
        assert_eq!(dirs.skills_dir(), p("/d/skills"));
        assert_eq!(
            dirs.provider_dir(&ProviderId::codex()),
            Some(p("/d/providers/codex"))
        );
        assert_eq!(dirs.artifacts_dir(), p("/d/artifacts"));
        assert_eq!(dirs.models_dir(), p("/d/models"));
        assert_eq!(dirs.checkpoints_dir(), p("/d/checkpoints"));
        assert_eq!(dirs.run_dir(), p("/d/run"));
        assert_eq!(dirs.local_api_token_file(), p("/d/local-api.token"));
    }

    #[test]
    fn provider_dir_is_one_component_below_providers() {
        use std::path::Component;
        let dirs = resolve(Os::Linux, &env(&[("DAROMADAR_HOME", "/d")])).unwrap();
        let providers = dirs.data.join("providers");
        for id in [ProviderId::claude(), ProviderId::codex(), ProviderId::agy()] {
            let dir = dirs.provider_dir(&id).unwrap();
            assert_eq!(dir.parent(), Some(providers.as_path()), "{id}");
            assert_eq!(dir.components().count(), providers.components().count() + 1);
            let rest = dir.strip_prefix(&providers).unwrap();
            assert!(
                rest.components().all(|c| matches!(c, Component::Normal(_))),
                "{id}"
            );
            assert_eq!(rest, Path::new(id.as_str()));
        }
        assert_eq!(dirs.provider_dir(&ProviderId::api("ollama").unwrap()), None);
        // the type is the guard: path-like text never becomes a ProviderId
        for bad in ["/etc", "../x", "claude/config", "..", "api:../x", "api:a/b"] {
            assert!(ProviderId::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn map_env_and_current_os() {
        let mut e = MapEnv::new().with("A", "1");
        e.set("B", "2");
        assert_eq!(e.get("A"), Some(OsString::from("1")));
        assert_eq!(e.get("B"), Some(OsString::from("2")));
        assert_eq!(e.get("C"), None);
        let expected = if cfg!(target_os = "macos") {
            Some(Os::MacOs)
        } else if cfg!(target_os = "linux") {
            Some(Os::Linux)
        } else {
            None
        };
        assert_eq!(Os::current(), expected);
    }
}
