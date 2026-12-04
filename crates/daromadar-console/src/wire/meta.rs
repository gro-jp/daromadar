//! `GET /api/v1/health` and `GET /api/v1/meta` (spec 09 §7.2).

use daromadar_types::WorkspaceId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The `/api/v1` version this crate serves (spec 09 §7.1).
pub const API_VERSION: u32 = 1;

/// The daemon's state in `GET /api/v1/health`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    /// Booting.
    Starting,
    /// Ready.
    Ok,
    /// Running, with a dependency down.
    Degraded,
    /// Shutting down.
    Stopping,
}

/// `GET /api/v1/health` (no authentication). A build with feature `dev-tools` adds `"dev_build": true`; a
/// release build leaves the key out (spec 09 §7.2, spec 00 §3.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthView {
    /// The daemon's state.
    pub status: HealthStatus,
    /// `true` only in a development build; absent otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev_build: bool,
}

/// `GET /api/v1/meta` (spec 09 §7.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaResponse {
    /// The daemon's version (`CARGO_PKG_VERSION` of the release).
    pub daemon_version: String,
    /// Always [`API_VERSION`].
    pub api_version: u32,
    /// Applied migration version per schema (`daromadar`, `zaamin`, …).
    pub schema_versions: BTreeMap<String, u32>,
    /// This daemon process's boot id.
    pub boot_id: uuid::Uuid,
    /// When this process started.
    pub started_at_ms: i64,
    /// The caller's workspace.
    pub workspace_id: WorkspaceId,
    /// The console's canonical origin, `http://127.0.0.1:<port>`.
    pub console_url: String,
    /// `true` in a development build (feature `dev-tools`).
    pub dev_build: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn health_dev_build_key_only_when_true() {
        let release = HealthView {
            status: HealthStatus::Ok,
            dev_build: false,
        };
        assert_eq!(
            serde_json::to_value(&release).unwrap(),
            json!({"status": "ok"})
        );
        let dev = HealthView {
            status: HealthStatus::Degraded,
            dev_build: true,
        };
        assert_eq!(
            serde_json::to_value(&dev).unwrap(),
            json!({"status": "degraded", "dev_build": true})
        );
        let parsed: HealthView = serde_json::from_value(json!({"status": "stopping"})).unwrap();
        assert!(!parsed.dev_build);
    }
}
