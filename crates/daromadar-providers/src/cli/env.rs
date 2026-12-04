//! The child environment (spec 05 §4.2): built from an allowlist, never inherited, because variables such as
//! `CLAUDE_CODE_SAFE_MODE` pass to children.
//!
//! [`BaseEnv`] is what the daemon copies from its own environment once, at boot (through an injected
//! [`EnvSource`]); [`child_env`] builds one turn's complete environment from it and the provider's additions. The
//! API-key variables (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY`, `GEMINI_API_KEY`) and
//! `CLAUDE_CODE_OAUTH_TOKEN` are never in it: an API key silently outranks the subscription in `claude -p` (spec 14
//! INV-07), and a secret value reaches a child only through the vault's env-var sink (`EnvSecretSource`, §3.2).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;

use daromadar_types::paths::{EnvSource, Os};

/// The directories every child's `PATH` starts with; the resolved vendor binary's directory follows.
pub const BASE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Variables a child never gets from [`child_env`], whatever a provider adds.
pub const NEVER_SET: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

/// The values copied from the daemon's environment at boot (§4.2).
#[derive(Clone, PartialEq, Eq)]
pub struct BaseEnv {
    os: Os,
    home: Option<OsString>,
    user: Option<OsString>,
    logname: Option<OsString>,
    dbus_session_bus_address: Option<OsString>,
    xdg_runtime_dir: Option<OsString>,
}

impl std::fmt::Debug for BaseEnv {
    /// Names which values are present only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BaseEnv")
            .field("os", &self.os)
            .field("home", &self.home.is_some())
            .field("user", &self.user.is_some())
            .field("logname", &self.logname.is_some())
            .finish_non_exhaustive()
    }
}

impl BaseEnv {
    /// Copies `HOME`, `USER`, `LOGNAME` and, on Linux, `DBUS_SESSION_BUS_ADDRESS` and `XDG_RUNTIME_DIR` (the Secret
    /// Service keyring for agy).
    pub fn capture(os: Os, env: &dyn EnvSource) -> BaseEnv {
        let linux = |key: &str| if os == Os::Linux { env.get(key) } else { None };
        BaseEnv {
            os,
            home: env.get("HOME"),
            user: env.get("USER"),
            logname: env.get("LOGNAME"),
            dbus_session_bus_address: linux("DBUS_SESSION_BUS_ADDRESS"),
            xdg_runtime_dir: linux("XDG_RUNTIME_DIR"),
        }
    }

    /// The OS the values were captured on.
    pub fn os(&self) -> Os {
        self.os
    }
}

/// `PATH` for a child: [`BASE_PATH`], then the directory of the resolved vendor binary unless it is already listed.
pub fn child_path(binary: &Path) -> OsString {
    let mut path = OsString::from(BASE_PATH);
    if let Some(dir) = binary.parent().filter(|d| !d.as_os_str().is_empty()) {
        let listed = BASE_PATH.split(':').any(|p| Path::new(p) == dir);
        if !listed {
            path.push(":");
            path.push(dir.as_os_str());
        }
    }
    path
}

/// One turn's complete environment (§4.2): `PATH`, `HOME` (the owner's, or `home_override` for agy's profile home),
/// `USER`, `LOGNAME`, `LANG` (`C.UTF-8` on Linux, `en_US.UTF-8` on macOS), `TERM=dumb`, `TMPDIR=<turn-dir>/tmp`, on
/// Linux `DBUS_SESSION_BUS_ADDRESS` and `XDG_RUNTIME_DIR`, then the provider's `additions` (§5.2, §6.2, §7.2), which
/// may replace a value above but never add a [`NEVER_SET`] variable.
pub fn child_env(
    base: &BaseEnv,
    binary: &Path,
    turn_dir: &Path,
    home_override: Option<&Path>,
    additions: &[(&str, &OsStr)],
) -> BTreeMap<OsString, OsString> {
    let mut env = BTreeMap::new();
    let mut put = |k: &str, v: Option<&OsStr>| {
        if let Some(v) = v {
            env.insert(OsString::from(k), v.to_owned());
        }
    };
    put("PATH", Some(child_path(binary).as_os_str()));
    put(
        "HOME",
        home_override.map(Path::as_os_str).or(base.home.as_deref()),
    );
    put("USER", base.user.as_deref());
    put("LOGNAME", base.logname.as_deref());
    let lang = match base.os {
        Os::Linux => "C.UTF-8",
        Os::MacOs => "en_US.UTF-8",
    };
    put("LANG", Some(OsStr::new(lang)));
    put("TERM", Some(OsStr::new("dumb")));
    put(
        "TMPDIR",
        Some(turn_dir.join(super::turn_dir::TMP_DIR).as_os_str()),
    );
    put(
        "DBUS_SESSION_BUS_ADDRESS",
        base.dbus_session_bus_address.as_deref(),
    );
    put("XDG_RUNTIME_DIR", base.xdg_runtime_dir.as_deref());
    for (k, v) in additions {
        if !NEVER_SET.contains(k) {
            put(k, Some(v));
        }
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::paths::MapEnv;

    fn daemon_env() -> MapEnv {
        MapEnv::new()
            .with("HOME", "/Users/o")
            .with("USER", "o")
            .with("LOGNAME", "o")
            .with("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/bus")
            .with("XDG_RUNTIME_DIR", "/run/user/1")
            .with("PATH", "/opt/evil:/usr/bin")
            .with("CLAUDE_CODE_SAFE_MODE", "1")
            .with("ANTHROPIC_API_KEY", "sk-ant")
            .with("ANTHROPIC_AUTH_TOKEN", "t")
            .with("OPENAI_API_KEY", "sk-oa")
            .with("GEMINI_API_KEY", "g")
            .with("UNRELATED", "x")
    }

    fn keys(env: &BTreeMap<OsString, OsString>) -> Vec<&str> {
        env.keys().map(|k| k.to_str().unwrap()).collect()
    }

    #[test]
    fn macos_env_is_exactly_the_allowlist() {
        let base = BaseEnv::capture(Os::MacOs, &daemon_env());
        assert_eq!(base.os(), Os::MacOs);
        let env = child_env(
            &base,
            Path::new("/Users/o/.local/share/claude/versions/2.1.332"),
            Path::new("/d/run/r/1-1-t"),
            None,
            &[(
                "CLAUDE_CONFIG_DIR",
                OsStr::new("/d/providers/claude/config"),
            )],
        );
        assert_eq!(
            keys(&env),
            [
                "CLAUDE_CONFIG_DIR",
                "HOME",
                "LANG",
                "LOGNAME",
                "PATH",
                "TERM",
                "TMPDIR",
                "USER"
            ]
        );
        let get = |k: &str| env.get(OsStr::new(k)).unwrap().to_str().unwrap();
        assert_eq!(
            get("PATH"),
            "/usr/bin:/bin:/usr/sbin:/sbin:/Users/o/.local/share/claude/versions"
        );
        assert_eq!(get("LANG"), "en_US.UTF-8");
        assert_eq!(get("TERM"), "dumb");
        assert_eq!(get("TMPDIR"), "/d/run/r/1-1-t/tmp");
        assert_eq!(get("HOME"), "/Users/o");
    }

    #[test]
    fn linux_env_copies_the_keyring_variables_and_drops_api_keys() {
        let base = BaseEnv::capture(Os::Linux, &daemon_env());
        let env = child_env(
            &base,
            Path::new("/usr/bin/agy"),
            Path::new("/t"),
            Some(Path::new("/d/providers/agy/home")),
            &[
                ("GEMINI_API_KEY", OsStr::new("leak")),
                ("CLAUDE_CODE_OAUTH_TOKEN", OsStr::new("leak")),
                ("AGY_CLI_DISABLE_AUTO_UPDATE", OsStr::new("true")),
            ],
        );
        assert_eq!(
            keys(&env),
            [
                "AGY_CLI_DISABLE_AUTO_UPDATE",
                "DBUS_SESSION_BUS_ADDRESS",
                "HOME",
                "LANG",
                "LOGNAME",
                "PATH",
                "TERM",
                "TMPDIR",
                "USER",
                "XDG_RUNTIME_DIR"
            ]
        );
        assert_eq!(env[OsStr::new("PATH")], OsStr::new(BASE_PATH));
        assert_eq!(env[OsStr::new("HOME")], OsStr::new("/d/providers/agy/home"));
        assert_eq!(env[OsStr::new("LANG")], OsStr::new("C.UTF-8"));
        for k in NEVER_SET {
            assert!(!env.contains_key(OsStr::new(k)));
        }
        let text = format!("{base:?}");
        assert!(!text.contains("/Users/o") && text.contains("home: true"));
    }

    #[test]
    fn missing_daemon_values_are_left_out() {
        let base = BaseEnv::capture(Os::MacOs, &MapEnv::new());
        let env = child_env(&base, Path::new("claude"), Path::new("/t"), None, &[]);
        assert_eq!(keys(&env), ["LANG", "PATH", "TERM", "TMPDIR"]);
        assert_eq!(
            child_path(Path::new("/bin/claude")),
            OsString::from(BASE_PATH)
        );
    }
}
