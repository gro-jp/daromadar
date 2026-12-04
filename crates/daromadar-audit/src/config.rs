//! [`AuditConfig`]: the `[audit]` table of `daromadar.toml` (spec 08 §19).
//!
//! The daemon's config loader deserialises the table into this struct (unknown keys are errors, missing keys take
//! the defaults below) and then calls [`AuditConfig::validate`]. Durations and sizes use spec 10 §9.2's unit strings
//! (`daromadar_types::config`), so the payload limit is `max_payload_size = "16KiB"` and the former
//! `max_payload_bytes` is an unknown key.

use std::path::{Path, PathBuf};

use daromadar_types::config::{ByteSize, DurationMs};
use serde::Deserialize;

/// The `[audit]` table (spec 08 §19).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuditConfig {
    /// A checkpoint is due when the head is this many events past the last one (default 256; spec 08 §7.3).
    pub checkpoint_every_events: u64,
    /// A checkpoint is due when this much time has passed since the last one and the chain grew by more than its
    /// own `audit.checkpoint_written` (default `"10m"`; spec 08 §7.3).
    pub checkpoint_every: DurationMs,
    /// Where checkpoint files go; `""` is `<data>/checkpoints/audit`, a relative path is relative to `<data>`
    /// ([`AuditConfig::checkpoint_dir_in`]).
    pub checkpoint_dir: String,
    /// The optional second checkpoint copy. Refused when non-empty until `m4-telemetry` ([`AuditConfig::validate`]).
    pub checkpoint_mirror_dir: String,
    /// The largest canonical payload (default `"16KiB"`; spec 08 §3.3 rule 5).
    pub max_payload_size: ByteSize,
    /// The capacity of the `after` queue (default 1,000; spec 08 §3.2).
    pub after_queue_max: usize,
}

impl AuditConfig {
    /// The default of `checkpoint_every_events`.
    pub const DEFAULT_CHECKPOINT_EVERY_EVENTS: u64 = 256;
    /// The default of `checkpoint_every`: ten minutes.
    pub const DEFAULT_CHECKPOINT_EVERY: DurationMs = DurationMs::from_ms(10 * 60 * 1000);
    /// The default of `max_payload_size`: 16 KiB.
    pub const DEFAULT_MAX_PAYLOAD_SIZE: ByteSize = ByteSize::from_bytes(16 * 1024);
    /// The default of `after_queue_max`.
    pub const DEFAULT_AFTER_QUEUE_MAX: usize = 1_000;

    /// The load-time rules (spec 08 §19): until `m4-telemetry` a non-empty `checkpoint_mirror_dir` is a
    /// configuration error naming that milestone (exit 78 for `serve`, spec 10 §9.2).
    pub fn validate(&self) -> Result<(), AuditConfigError> {
        if !self.checkpoint_mirror_dir.is_empty() {
            return Err(AuditConfigError::MirrorDirNotYet);
        }
        Ok(())
    }

    /// The checkpoint directory for the data directory `data`: `<data>/checkpoints/audit` when
    /// `checkpoint_dir` is empty, `<data>/<checkpoint_dir>` when it is relative, else `checkpoint_dir` itself.
    pub fn checkpoint_dir_in(&self, data: &Path) -> PathBuf {
        if self.checkpoint_dir.is_empty() {
            data.join("checkpoints").join("audit")
        } else {
            data.join(&self.checkpoint_dir)
        }
    }
}

impl Default for AuditConfig {
    fn default() -> Self {
        AuditConfig {
            checkpoint_every_events: Self::DEFAULT_CHECKPOINT_EVERY_EVENTS,
            checkpoint_every: Self::DEFAULT_CHECKPOINT_EVERY,
            checkpoint_dir: String::new(),
            checkpoint_mirror_dir: String::new(),
            max_payload_size: Self::DEFAULT_MAX_PAYLOAD_SIZE,
            after_queue_max: Self::DEFAULT_AFTER_QUEUE_MAX,
        }
    }
}

/// An `[audit]` value that loads but is not accepted (spec 08 §19). The message names the key and the rule, never
/// the value.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AuditConfigError {
    /// `audit.checkpoint_mirror_dir` is set before `m4-telemetry`.
    #[error(
        "audit.checkpoint_mirror_dir is accepted from milestone m4-telemetry; leave it empty until then"
    )]
    MirrorDirNotYet,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_spec_08_section_19() {
        let c = AuditConfig::default();
        assert_eq!(c.checkpoint_every_events, 256);
        assert_eq!(c.checkpoint_every.as_ms(), 600_000);
        assert_eq!(c.checkpoint_dir, "");
        assert_eq!(c.checkpoint_mirror_dir, "");
        assert_eq!(c.max_payload_size.bytes(), 16_384);
        assert_eq!(c.after_queue_max, 1_000);
        assert_eq!(c.validate(), Ok(()));
        // An empty table loads as the defaults.
        assert_eq!(serde_json::from_value::<AuditConfig>(json!({})).unwrap(), c);
    }

    #[test]
    fn values_parse_as_unit_strings() {
        let c: AuditConfig = serde_json::from_value(json!({
            "checkpoint_every_events": 10,
            "checkpoint_every": "30s",
            "checkpoint_dir": "/srv/cp",
            "max_payload_size": "16KiB",
            "after_queue_max": 5,
        }))
        .unwrap();
        assert_eq!(c.checkpoint_every_events, 10);
        assert_eq!(c.checkpoint_every.as_ms(), 30_000);
        assert_eq!(c.max_payload_size.bytes(), 16_384);
        assert_eq!(c.after_queue_max, 5);
        // Decimal units and a bare number are errors.
        assert!(
            serde_json::from_value::<AuditConfig>(json!({"max_payload_size": "16KB"})).is_err()
        );
        assert!(serde_json::from_value::<AuditConfig>(json!({"checkpoint_every": 600})).is_err());
    }

    #[test]
    fn unknown_keys_are_errors() {
        for key in ["max_payload_bytes", "checkpoint_every_ms", "mirror"] {
            let err = serde_json::from_value::<AuditConfig>(json!({ key: 1 })).unwrap_err();
            assert!(err.to_string().contains("unknown field"), "{key}: {err}");
        }
    }

    #[test]
    fn a_mirror_dir_is_refused_until_m4_telemetry() {
        let c: AuditConfig =
            serde_json::from_value(json!({"checkpoint_mirror_dir": "/Volumes/usb/cp"})).unwrap();
        let err = c.validate().unwrap_err();
        assert_eq!(err, AuditConfigError::MirrorDirNotYet);
        let text = err.to_string();
        assert!(text.contains("audit.checkpoint_mirror_dir"));
        assert!(text.contains("m4-telemetry"));
        assert!(!text.contains("usb"), "the value is never echoed");
    }

    #[test]
    fn checkpoint_dir_resolves_against_the_data_dir() {
        let data = Path::new("/data");
        let mut c = AuditConfig::default();
        assert_eq!(
            c.checkpoint_dir_in(data),
            PathBuf::from("/data/checkpoints/audit")
        );
        c.checkpoint_dir = "cp".into();
        assert_eq!(c.checkpoint_dir_in(data), PathBuf::from("/data/cp"));
        c.checkpoint_dir = "/elsewhere".into();
        assert_eq!(c.checkpoint_dir_in(data), PathBuf::from("/elsewhere"));
    }
}
