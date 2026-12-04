//! [`McpConfig`]: the `[mcp]` table of `daromadar.toml` (spec 16 §10, copied in spec 10 §9.2) and its boot checks.
//!
//! Values follow spec 10 §9.2's rule: durations and sizes are unit strings parsed by
//! [`daromadar_types::config`], key names carry no unit suffix, and the table is `deny_unknown_fields`, so
//! `client_timeout_ms`, `port` or `path` fail to load. The MCP path is fixed at `/mcp` and the port is part of
//! `bind`.
//!
//! ```
//! use daromadar_mcp::McpConfig;
//! use daromadar_types::config::DurationMs;
//! let cfg: McpConfig = serde_json::from_str(r#"{"client_timeout": "10m"}"#)?;
//! cfg.validate(DurationMs::from_ms(30_000))?;               // daemon.shutdown_grace = "30s"
//! assert_eq!(cfg.max_call_ms(), 540_000);                   // client_timeout - 60 s
//! assert_eq!(cfg.bind_addr()?.port(), 0);                   // "127.0.0.1:0": port chosen at boot
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Errors never quote the rejected value (spec 00 §11.3, spec 10 §9.2): a value pasted into the wrong key may be
//! a secret.

use daromadar_types::config::{ByteSize, DurationMs};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// The `[mcp]` table (spec 16 §10). Every key is optional; missing keys take spec 16's defaults.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct McpConfig {
    /// `bind`: `"127.0.0.1:<port>"`; port 0 (the default) is chosen at boot. The host must be the literal
    /// `127.0.0.1` (spec 16 §2.1): no other address, no `::1`, no `localhost` resolution.
    pub bind: String,
    /// `allowed_origins`: exact `Origin` values accepted when an `Origin` header is present (default empty, so
    /// any present `Origin` is refused; spec 14 INV-15).
    pub allowed_origins: Vec<String>,
    /// `max_request_size` (default `"4MiB"`).
    pub max_request_size: ByteSize,
    /// `client_timeout` (default `"600s"`), written into the per-turn client configs (spec 16 §4.5).
    pub client_timeout: DurationMs,
    /// `sse_keep_alive`: refused when set until M2b (`m2b-mcp`, spec 16 §3.5).
    pub sse_keep_alive: Option<DurationMs>,
    /// `progress_interval`: refused when set until M2b (`m2b-mcp`, spec 16 §3.5).
    pub progress_interval: Option<DurationMs>,
    /// `max_concurrent_calls_per_turn` (default 8), enforced by the dispatcher (spec 16 §7.4 step 2c).
    pub max_concurrent_calls_per_turn: u32,
    /// `init_gate_wait` (default `"5s"`, 1 s to 10 s): the longest hold of a `tools/call` before the init gate
    /// opened (spec 16 §7.1 rule 6); the dispatcher enforces it.
    pub init_gate_wait: DurationMs,
    /// `token_grace` (default `"60s"`), added to `routing.toml defaults.turn_timeout` for the token expiry
    /// (spec 16 §4.1).
    pub token_grace: DurationMs,
    /// `auth_cache_entries` (default 256): capacity of the [`AuthCache`](crate::AuthCache).
    pub auth_cache_entries: u32,
    /// `auth_cache_ttl` (default `"5s"`, at most 60 s): the longest a positive lookup is served from the cache.
    pub auth_cache_ttl: DurationMs,
    /// `shutdown_grace` (default `"15s"`, below `daemon.shutdown_grace`).
    pub shutdown_grace: DurationMs,
}

/// A boot check of [`McpConfig::validate`] failed (exit 78 CONFIG, spec 09 §9.2). Messages name the key and the
/// rule, never the value.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum McpConfigError {
    /// `mcp.bind` is not `<host>:<port>` with a decimal port.
    #[error("mcp.bind: expected \"127.0.0.1:<port>\"")]
    InvalidBind,
    /// `mcp.bind` names another host than the literal `127.0.0.1`.
    #[error("mcp.bind: the host must be 127.0.0.1 (the MCP server listens on IPv4 loopback only)")]
    NonLoopbackBind,
    /// `mcp.client_timeout` is below 120 s.
    #[error("mcp.client_timeout: must be at least 120s")]
    ClientTimeoutTooSmall,
    /// `mcp.auth_cache_ttl` is above 60 s.
    #[error("mcp.auth_cache_ttl: must be at most 60s")]
    AuthCacheTtlTooLarge,
    /// `mcp.init_gate_wait` is outside 1 s to 10 s.
    #[error("mcp.init_gate_wait: must be between 1s and 10s")]
    InitGateWaitOutOfRange,
    /// `mcp.shutdown_grace` is not below `daemon.shutdown_grace`.
    #[error("mcp.shutdown_grace: must be smaller than daemon.shutdown_grace")]
    ShutdownGraceNotBelowDaemon,
    /// A key that later milestone accepts is set (spec 10 §9.2 "Keys refused at load until their milestone").
    #[error("{key}: not accepted before milestone {milestone}; remove the key")]
    NotYetAccepted {
        /// The key path, for example `mcp.sse_keep_alive`.
        key: &'static str,
        /// The milestone that accepts it.
        milestone: &'static str,
    },
}

impl McpConfig {
    /// The only host `mcp.bind` may name.
    pub const BIND_HOST: &'static str = "127.0.0.1";
    /// The smallest accepted `client_timeout` (120 s).
    pub const MIN_CLIENT_TIMEOUT_MS: u64 = 120_000;
    /// What `max_call` leaves of `client_timeout` for the late answer (60 s, spec 16 §4.5, §8.3).
    pub const MAX_CALL_MARGIN_MS: u64 = 60_000;
    /// The largest accepted `auth_cache_ttl` (60 s).
    pub const MAX_AUTH_CACHE_TTL_MS: u64 = 60_000;
    /// The accepted range of `init_gate_wait` (1 s to 10 s).
    pub const INIT_GATE_WAIT_RANGE_MS: std::ops::RangeInclusive<u64> = 1_000..=10_000;

    /// Runs spec 16 §10's boot checks that concern `[mcp]`: the bind host, `client_timeout ≥ 120s`,
    /// `auth_cache_ttl ≤ 60s`, `1s ≤ init_gate_wait ≤ 10s`, `shutdown_grace < daemon.shutdown_grace`, and the
    /// keys refused until M2b. The checks that compare `[tools]` maximums with [`Self::max_call_ms`] belong to the
    /// tools configuration; the daemon runs both.
    pub fn validate(&self, daemon_shutdown_grace: DurationMs) -> Result<(), McpConfigError> {
        if self.sse_keep_alive.is_some() {
            return Err(McpConfigError::NotYetAccepted {
                key: "mcp.sse_keep_alive",
                milestone: "M2b",
            });
        }
        if self.progress_interval.is_some() {
            return Err(McpConfigError::NotYetAccepted {
                key: "mcp.progress_interval",
                milestone: "M2b",
            });
        }
        self.bind_addr()?;
        if self.client_timeout.as_ms() < Self::MIN_CLIENT_TIMEOUT_MS {
            return Err(McpConfigError::ClientTimeoutTooSmall);
        }
        if self.auth_cache_ttl.as_ms() > Self::MAX_AUTH_CACHE_TTL_MS {
            return Err(McpConfigError::AuthCacheTtlTooLarge);
        }
        if !Self::INIT_GATE_WAIT_RANGE_MS.contains(&self.init_gate_wait.as_ms()) {
            return Err(McpConfigError::InitGateWaitOutOfRange);
        }
        if self.shutdown_grace.as_ms() >= daemon_shutdown_grace.as_ms() {
            return Err(McpConfigError::ShutdownGraceNotBelowDaemon);
        }
        Ok(())
    }

    /// The listener address: `127.0.0.1` and the configured port (0 = ephemeral).
    pub fn bind_addr(&self) -> Result<SocketAddr, McpConfigError> {
        let (host, port) = self
            .bind
            .rsplit_once(':')
            .ok_or(McpConfigError::InvalidBind)?;
        if host != Self::BIND_HOST {
            return Err(McpConfigError::NonLoopbackBind);
        }
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(McpConfigError::InvalidBind);
        }
        let port: u16 = port.parse().map_err(|_| McpConfigError::InvalidBind)?;
        Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
    }

    /// `max_call = client_timeout − 60 s` (spec 16 §4.5): the server-side bound of every `tools/call`, and the
    /// backstop that the `[tools]` maximums must stay below. Derived, not a key.
    pub fn max_call_ms(&self) -> u64 {
        self.client_timeout
            .as_ms()
            .saturating_sub(Self::MAX_CALL_MARGIN_MS)
    }
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            bind: format!("{}:0", Self::BIND_HOST),
            allowed_origins: Vec::new(),
            max_request_size: ByteSize::from_bytes(4 * 1024 * 1024),
            client_timeout: DurationMs::from_ms(600_000),
            sse_keep_alive: None,
            progress_interval: None,
            max_concurrent_calls_per_turn: 8,
            init_gate_wait: DurationMs::from_ms(5_000),
            token_grace: DurationMs::from_ms(60_000),
            auth_cache_entries: 256,
            auth_cache_ttl: DurationMs::from_ms(5_000),
            shutdown_grace: DurationMs::from_ms(15_000),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAEMON_GRACE: DurationMs = DurationMs::from_ms(30_000);

    fn parse(json: &str) -> Result<McpConfig, serde_json::Error> {
        serde_json::from_str(json)
    }

    fn with(json: &str) -> McpConfig {
        parse(json).unwrap()
    }

    #[test]
    fn defaults_parse_from_empty_tables() {
        let cfg = with("{}");
        assert_eq!(cfg, McpConfig::default());
        assert_eq!(cfg.bind, "127.0.0.1:0");
        assert!(cfg.allowed_origins.is_empty());
        assert_eq!(cfg.max_request_size, "4MiB".parse::<ByteSize>().unwrap());
        assert_eq!(cfg.client_timeout, "600s".parse::<DurationMs>().unwrap());
        assert_eq!(cfg.sse_keep_alive, None);
        assert_eq!(cfg.progress_interval, None);
        assert_eq!(cfg.max_concurrent_calls_per_turn, 8);
        assert_eq!(cfg.init_gate_wait, "5s".parse::<DurationMs>().unwrap());
        assert_eq!(cfg.token_grace, "60s".parse::<DurationMs>().unwrap());
        assert_eq!(cfg.auth_cache_entries, 256);
        assert_eq!(cfg.auth_cache_ttl, "5s".parse::<DurationMs>().unwrap());
        assert_eq!(cfg.shutdown_grace, "15s".parse::<DurationMs>().unwrap());
        assert_eq!(cfg.validate(DAEMON_GRACE), Ok(()));
    }

    #[test]
    fn unit_strings_parsed() {
        let cfg = with(
            r#"{"max_request_size": "1MiB", "client_timeout": "10m", "init_gate_wait": "2500ms",
                "token_grace": "2m", "auth_cache_ttl": "1s", "shutdown_grace": "10s"}"#,
        );
        assert_eq!(cfg.max_request_size.bytes(), 1024 * 1024);
        assert_eq!(cfg.client_timeout.as_ms(), 600_000);
        assert_eq!(cfg.init_gate_wait.as_ms(), 2_500);
        assert_eq!(cfg.token_grace.as_ms(), 120_000);
        assert_eq!(cfg.auth_cache_ttl.as_ms(), 1_000);
        assert_eq!(cfg.shutdown_grace.as_ms(), 10_000);
        assert_eq!(cfg.validate(DAEMON_GRACE), Ok(()));
        // A bare number, a unitless string and a decimal size unit are value errors.
        assert!(parse(r#"{"client_timeout": 600000}"#).is_err());
        assert!(parse(r#"{"client_timeout": "600"}"#).is_err());
        assert!(parse(r#"{"max_request_size": "4MB"}"#).is_err());
    }

    #[test]
    fn unit_suffixed_key_rejected() {
        for key in [
            r#"{"client_timeout_ms": 600000}"#,
            r#"{"max_request_bytes": 4194304}"#,
            r#"{"port": 0}"#,
            r#"{"path": "/mcp"}"#,
        ] {
            let err = parse(key).unwrap_err().to_string();
            assert!(err.contains("unknown field"), "{key}: {err}");
        }
    }

    #[test]
    fn bind_non_loopback_rejected() {
        for bind in [
            "0.0.0.0:0",
            "127.0.0.2:0",
            "localhost:0",
            "[::1]:0",
            "[::]:0",
            "192.168.1.5:3000",
        ] {
            let cfg = McpConfig {
                bind: bind.to_owned(),
                ..McpConfig::default()
            };
            assert_eq!(
                cfg.validate(DAEMON_GRACE),
                Err(McpConfigError::NonLoopbackBind),
                "{bind}"
            );
            let message = McpConfigError::NonLoopbackBind.to_string();
            assert!(!message.contains(bind), "the error never quotes the value");
        }
        for bind in [
            "127.0.0.1",
            "127.0.0.1:",
            "127.0.0.1:x",
            "127.0.0.1:+1",
            "127.0.0.1:65536",
        ] {
            let cfg = McpConfig {
                bind: bind.to_owned(),
                ..McpConfig::default()
            };
            assert_eq!(cfg.bind_addr(), Err(McpConfigError::InvalidBind), "{bind}");
        }
    }

    #[test]
    fn bind_port_zero_is_ephemeral() {
        let addr = McpConfig::default().bind_addr().unwrap();
        assert_eq!(addr, "127.0.0.1:0".parse::<SocketAddr>().unwrap());
        // A fixed port is accepted for debugging.
        let fixed = with(r#"{"bind": "127.0.0.1:8123"}"#);
        assert_eq!(fixed.bind_addr().unwrap().port(), 8123);
        assert_eq!(fixed.validate(DAEMON_GRACE), Ok(()));
    }

    #[test]
    fn init_gate_wait_outside_1s_to_10s_rejected() {
        for (wait, ok) in [
            ("999ms", false),
            ("1s", true),
            ("10s", true),
            ("10001ms", false),
            ("0", false),
        ] {
            let cfg = with(&format!(r#"{{"init_gate_wait": "{wait}"}}"#));
            let expected = if ok {
                Ok(())
            } else {
                Err(McpConfigError::InitGateWaitOutOfRange)
            };
            assert_eq!(cfg.validate(DAEMON_GRACE), expected, "{wait}");
        }
    }

    #[test]
    fn max_call_derived_from_client_timeout() {
        assert_eq!(McpConfig::default().max_call_ms(), 540_000);
        assert_eq!(with(r#"{"client_timeout": "120s"}"#).max_call_ms(), 60_000);
        assert_eq!(with(r#"{"client_timeout": "1h"}"#).max_call_ms(), 3_540_000);
    }

    #[test]
    fn other_boot_checks() {
        assert_eq!(
            with(r#"{"client_timeout": "119s"}"#).validate(DAEMON_GRACE),
            Err(McpConfigError::ClientTimeoutTooSmall)
        );
        assert_eq!(
            with(r#"{"client_timeout": "120s"}"#).validate(DAEMON_GRACE),
            Ok(())
        );
        assert_eq!(
            with(r#"{"auth_cache_ttl": "61s"}"#).validate(DAEMON_GRACE),
            Err(McpConfigError::AuthCacheTtlTooLarge)
        );
        assert_eq!(
            with(r#"{"auth_cache_ttl": "60s"}"#).validate(DAEMON_GRACE),
            Ok(())
        );
        assert_eq!(
            with(r#"{"shutdown_grace": "30s"}"#).validate(DAEMON_GRACE),
            Err(McpConfigError::ShutdownGraceNotBelowDaemon)
        );
        assert_eq!(
            with(r#"{"shutdown_grace": "29s"}"#).validate(DAEMON_GRACE),
            Ok(())
        );
    }

    #[test]
    fn sse_keys_refused_until_m2b() {
        for (json, key) in [
            (r#"{"sse_keep_alive": "15s"}"#, "mcp.sse_keep_alive"),
            (r#"{"progress_interval": "30s"}"#, "mcp.progress_interval"),
        ] {
            let err = with(json).validate(DAEMON_GRACE).unwrap_err();
            assert_eq!(
                err,
                McpConfigError::NotYetAccepted {
                    key,
                    milestone: "M2b"
                }
            );
            assert!(err.to_string().contains("M2b"));
            assert!(err.to_string().contains(key));
        }
    }
}
