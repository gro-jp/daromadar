//! [`ToolsConfig`]: the `[tools]` table of `daromadar.toml` (spec 16 §10) plus the two values the daemon adds,
//! `[dev] tools` and the dev effects log path.
//!
//! The defaults below are spec 16 §10's. Reading the table from TOML (unit strings, `deny_unknown_fields`) and
//! the boot checks (`max_result_chars ≤ 50000`, tool maximums below the client backstop, `default_timeout ≤
//! max_timeout`) arrive with the result-shaping package of M2, which also uses most of these values. Until the
//! four Claude probes of spec 11 decision 62 have run, `max_result_chars` stays at its default of 45 000.

use daromadar_types::config::{ByteSize, DurationMs};
use std::path::PathBuf;

/// Tool settings handed to the catalog and the handlers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolsConfig {
    /// `[tools] browser`: `false` drops the `browser_*` group at boot.
    pub browser: bool,
    /// `[tools] workspace`: `false` drops the `workspace_*` group at boot.
    pub workspace: bool,
    /// `[tools] max_result_chars` (default 45 000; boot refuses more than 50 000).
    pub max_result_chars: u32,
    /// `[tools] max_error_chars` (default 10 000).
    pub max_error_chars: u32,
    /// `[tools.screenshot]`.
    pub screenshot: ScreenshotConfig,
    /// `[tools.http]`.
    pub http: HttpToolConfig,
    /// `[tools.workspace_exec]`.
    pub workspace_exec: WorkspaceExecConfig,
    /// `[dev] tools`: lists `dev_effect_append`. Honoured only in a build with feature `dev-tools`; a build
    /// without it refuses the `[dev]` table at boot (spec 00 §3.4).
    pub dev_tools: bool,
    /// Where `dev_effect_append` appends (`<data>/dev/effects.log`), set by the daemon from its `Dirs`; not a
    /// `daromadar.toml` key (spec 16 §5.4.31).
    pub dev_log_path: Option<PathBuf>,
}

/// `[tools.screenshot]` (spec 16 §6.5).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ScreenshotConfig {
    /// Longest edge after downscaling (default 1280).
    pub max_edge_px: u32,
    /// JPEG quality (default 75).
    pub jpeg_quality: u8,
    /// Byte cap of the encoded image (default `"800KiB"`, 819 200 bytes).
    pub max_size: ByteSize,
}

/// `[tools.http]` (spec 16 §9.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HttpToolConfig {
    /// Timeout when the call names none (default `"30s"`).
    pub default_timeout: DurationMs,
    /// Largest accepted timeout (default `"120s"`).
    pub max_timeout: DurationMs,
    /// Largest response body (default `"10MiB"`).
    pub max_response_size: ByteSize,
}

/// `[tools.workspace_exec]` (spec 16 §9.5).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceExecConfig {
    /// Timeout when the call names none (default `"120s"`).
    pub default_timeout: DurationMs,
    /// Largest accepted timeout (default `"480s"`).
    pub max_timeout: DurationMs,
}

impl ToolsConfig {
    /// The default of `max_result_chars`.
    pub const DEFAULT_MAX_RESULT_CHARS: u32 = 45_000;
    /// The boot cap of `max_result_chars`.
    pub const MAX_RESULT_CHARS_CAP: u32 = 50_000;
    /// The default of `max_error_chars`.
    pub const DEFAULT_MAX_ERROR_CHARS: u32 = 10_000;
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            browser: true,
            workspace: true,
            max_result_chars: Self::DEFAULT_MAX_RESULT_CHARS,
            max_error_chars: Self::DEFAULT_MAX_ERROR_CHARS,
            screenshot: ScreenshotConfig::default(),
            http: HttpToolConfig::default(),
            workspace_exec: WorkspaceExecConfig::default(),
            dev_tools: false,
            dev_log_path: None,
        }
    }
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        Self {
            max_edge_px: 1280,
            jpeg_quality: 75,
            max_size: ByteSize::from_bytes(800 * 1024),
        }
    }
}

impl Default for HttpToolConfig {
    fn default() -> Self {
        Self {
            default_timeout: DurationMs::from_ms(30_000),
            max_timeout: DurationMs::from_ms(120_000),
            max_response_size: ByteSize::from_bytes(10 * 1024 * 1024),
        }
    }
}

impl Default for WorkspaceExecConfig {
    fn default() -> Self {
        Self {
            default_timeout: DurationMs::from_ms(120_000),
            max_timeout: DurationMs::from_ms(480_000),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_spec_16_section_10() {
        let cfg = ToolsConfig::default();
        assert!(cfg.browser && cfg.workspace && !cfg.dev_tools);
        assert_eq!(cfg.max_result_chars, 45_000);
        assert!(cfg.max_result_chars <= ToolsConfig::MAX_RESULT_CHARS_CAP);
        assert_eq!(cfg.max_error_chars, 10_000);
        assert_eq!(cfg.screenshot.max_edge_px, 1280);
        assert_eq!(cfg.screenshot.jpeg_quality, 75);
        assert_eq!(
            cfg.screenshot.max_size,
            "800KiB".parse::<ByteSize>().unwrap()
        );
        assert_eq!(
            cfg.http.default_timeout,
            "30s".parse::<DurationMs>().unwrap()
        );
        assert_eq!(cfg.http.max_timeout, "120s".parse::<DurationMs>().unwrap());
        assert_eq!(
            cfg.http.max_response_size,
            "10MiB".parse::<ByteSize>().unwrap()
        );
        assert_eq!(
            cfg.workspace_exec.default_timeout,
            "120s".parse::<DurationMs>().unwrap()
        );
        assert_eq!(
            cfg.workspace_exec.max_timeout,
            "480s".parse::<DurationMs>().unwrap()
        );
        assert_eq!(cfg.dev_log_path, None);
    }
}
