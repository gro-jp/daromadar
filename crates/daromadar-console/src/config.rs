//! The `[console]` and `[api]` tables of `daromadar.toml` (spec 09 §11) and their validation.
//!
//! Spec 09 owns these keys and their defaults; spec 10 §9.2 lists them and the daemon's loader reads the file.
//! Every table refuses unknown keys, durations and sizes are unit strings (`"12h"`, `"1MiB"`), and a key never
//! carries a unit suffix. Validation errors name the key and never echo its value (spec 00 §11.3).
//!
//! At milestone M2 the API reads `listen` and `max_body_size`; the session, SSE, login and password-hash keys
//! already parse and keep their defaults until `m7-console` uses them.

use daromadar_types::config::{ByteSize, DurationMs};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// The default `console.listen` (spec 00 §11.7).
pub const DEFAULT_LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3939);

/// A `[console]` or `[api]` value that breaks a rule of spec 09 §11.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// `console.listen` is not a loopback address (spec 09 §2.1, spec 14 INV-15).
    #[error(
        "console.listen must be 127.0.0.1 with a port (spec 14 INV-15); nothing may bind 0.0.0.0"
    )]
    NonLoopbackListen,
    /// `api.reauth_extra` is not empty; v1 accepts only `[]` (owner decision D8, spec 09 §3.6).
    #[error(
        "api.reauth_extra must be [] in v1; approval decisions made with the local API token need no password"
    )]
    ReauthExtraNotEmpty,
}

/// `[console.password_hash]`: Argon2id parameters, recorded in each PHC string (spec 09 §3.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PasswordHashConfig {
    /// Memory cost in KiB.
    pub m_cost_kib: u32,
    /// Iterations.
    pub t_cost: u32,
    /// Parallelism.
    pub p_cost: u32,
}

impl Default for PasswordHashConfig {
    fn default() -> Self {
        Self {
            m_cost_kib: 65_536,
            t_cost: 3,
            p_cost: 1,
        }
    }
}

/// `[console]` (spec 09 §11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ConsoleConfig {
    /// Loopback listen address of the console and `/api/v1`; there is no `bind` key.
    pub listen: SocketAddr,
    /// Adds `Secure` to the session cookie (spec 09 §3.4).
    pub cookie_secure: bool,
    /// Idle session lifetime.
    pub session_idle: DurationMs,
    /// Absolute session lifetime.
    pub session_absolute: DurationMs,
    /// The one re-authentication window (spec 09 §3.6).
    pub reauth_window: DurationMs,
    /// Request body cap (spec 09 §2.2).
    pub max_body_size: ByteSize,
    /// Event bus capacity per stream.
    pub sse_channel_capacity: u32,
    /// SSE keep-alive interval.
    pub sse_keepalive: DurationMs,
    /// How often an open stream re-checks its authentication.
    pub sse_auth_recheck: DurationMs,
    /// Open streams per caller.
    pub sse_max_per_caller: u32,
    /// Largest audit-seq gap the global stream catches up on.
    pub sse_resume_max: u32,
    /// Consecutive login failures before the lock.
    pub login_max_failures: u32,
    /// The longest login lock.
    pub login_max_lock: DurationMs,
    /// Argon2id parameters.
    pub password_hash: PasswordHashConfig,
}

impl Default for ConsoleConfig {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN,
            cookie_secure: false,
            session_idle: DurationMs::from_ms(12 * 3_600_000),
            session_absolute: DurationMs::from_ms(7 * 86_400_000),
            reauth_window: DurationMs::from_ms(5 * 60_000),
            max_body_size: ByteSize::from_bytes(1 << 20),
            sse_channel_capacity: 1024,
            sse_keepalive: DurationMs::from_ms(15_000),
            sse_auth_recheck: DurationMs::from_ms(60_000),
            sse_max_per_caller: 16,
            sse_resume_max: 1000,
            login_max_failures: 5,
            login_max_lock: DurationMs::from_ms(15 * 60_000),
            password_hash: PasswordHashConfig::default(),
        }
    }
}

impl ConsoleConfig {
    /// Checks the rules of spec 09 §11: `listen` is a loopback address.
    pub fn validate(&self) -> Result<(), ConfigError> {
        ensure_loopback(self.listen)
    }

    /// The canonical origin `http://127.0.0.1:<port>` (spec 09 §2.1).
    pub fn canonical_origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.listen.port())
    }

    /// `max_body_size` as a `usize` (saturating on 32-bit targets).
    pub fn max_body_bytes(&self) -> usize {
        usize::try_from(self.max_body_size.bytes()).unwrap_or(usize::MAX)
    }
}

/// `[api]` (spec 09 §11).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ApiConfig {
    /// Extra routes that need re-authentication; v1 accepts only `[]` and has no `approval_any` value.
    pub reauth_extra: Vec<String>,
}

impl ApiConfig {
    /// Checks that `reauth_extra` is empty.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.reauth_extra.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::ReauthExtraNotEmpty)
        }
    }
}

/// `Ok` only for `127.0.0.1` (any port): spec 14 INV-15 lets the console bind nothing else, and spec 09 §2.1's Host
/// guard redirects every other loopback name to that canonical origin.
pub fn ensure_loopback(addr: SocketAddr) -> Result<(), ConfigError> {
    if addr.ip() == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) {
        Ok(())
    } else {
        Err(ConfigError::NonLoopbackListen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<ConsoleConfig, toml::de::Error> {
        toml::from_str(text)
    }

    #[test]
    fn non_loopback_listen_rejected() {
        for bad in [
            "0.0.0.0:3939",
            "192.168.1.2:3939",
            "[::]:3939",
            "[2001:db8::1]:3939",
            "127.0.0.5:4000",
            "[::1]:3939",
        ] {
            let cfg = parse(&format!("listen = \"{bad}\"")).unwrap();
            assert_eq!(cfg.validate(), Err(ConfigError::NonLoopbackListen), "{bad}");
        }
        for good in ["127.0.0.1:3939", "127.0.0.1:4000"] {
            let cfg = parse(&format!("listen = \"{good}\"")).unwrap();
            assert_eq!(cfg.validate(), Ok(()), "{good}");
        }
        assert!(
            parse("bind = \"127.0.0.1:3939\"").is_err(),
            "console.bind is an unknown key"
        );
        let msg = ConfigError::NonLoopbackListen.to_string();
        assert!(msg.contains("console.listen") && !msg.contains("192.168"));
    }

    #[test]
    fn config_unit_strings() {
        let defaults = parse("").unwrap();
        assert_eq!(defaults, ConsoleConfig::default());
        assert_eq!(defaults.validate(), Ok(()));
        let text = toml::to_string(&defaults).unwrap();
        assert_eq!(parse(&text).unwrap(), defaults, "defaults round-trip");
        let cfg = parse(
            "session_idle = \"12h\"\nreauth_window = \"5m\"\nmax_body_size = \"1MiB\"\n\
             [password_hash]\nt_cost = 4\n",
        )
        .unwrap();
        assert_eq!(cfg.session_idle.as_ms(), 43_200_000);
        assert_eq!(cfg.reauth_window.as_ms(), 300_000);
        assert_eq!(cfg.max_body_size.bytes(), 1_048_576);
        assert_eq!(cfg.max_body_bytes(), 1_048_576);
        assert_eq!(cfg.password_hash.t_cost, 4);
        assert_eq!(cfg.password_hash.m_cost_kib, 65_536);
        assert!(
            parse("session_idle_ms = 43200000").is_err(),
            "unit suffix is an unknown key"
        );
        assert!(
            parse("session_idle = 43200000").is_err(),
            "a bare number is not a duration"
        );
        assert!(parse("[password_hash]\nsalt = 1").is_err());
        assert_eq!(defaults.canonical_origin(), "http://127.0.0.1:3939");
    }

    #[test]
    fn api_reauth_extra_must_be_empty() {
        let ok: ApiConfig = toml::from_str("reauth_extra = []").unwrap();
        assert_eq!(ok.validate(), Ok(()));
        let bad: ApiConfig = toml::from_str("reauth_extra = [\"approval_any\"]").unwrap();
        assert_eq!(bad.validate(), Err(ConfigError::ReauthExtraNotEmpty));
        assert!(toml::from_str::<ApiConfig>("approval_any = true").is_err());
    }
}
