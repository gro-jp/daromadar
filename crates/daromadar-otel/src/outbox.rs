//! The telemetry outbox record (spec 08 §14.3, §15.1).
//!
//! [`OutboxRecord`] is the record type of spec 13's `Emit.outbox`: `ControlStore` methods insert it into
//! `daromadar.telemetry_outbox` in the same transaction as the entity update. The table, `Emit.outbox` and the
//! insert exist from M2, but no producer passes a record before `m4-telemetry` (spec 08 §15.1 "By milestone").

use daromadar_types::WorkspaceId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The ClickHouse table an outbox row is delivered to (spec 08 §14.3); stored in `telemetry_outbox.target` as the
/// snake_case name, the values of spec 13's `target` CHECK.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalyticsTable {
    LlmTurns,
    ToolCalls,
    EgressEvents,
    Approvals,
    AuditCheckpoints,
}

impl AnalyticsTable {
    /// Every table, in spec 08 §14.3 order.
    pub const ALL: &'static [AnalyticsTable] = &[
        AnalyticsTable::LlmTurns,
        AnalyticsTable::ToolCalls,
        AnalyticsTable::EgressEvents,
        AnalyticsTable::Approvals,
        AnalyticsTable::AuditCheckpoints,
    ];

    /// The stored name (`telemetry_outbox.target`).
    pub const fn as_str(self) -> &'static str {
        match self {
            AnalyticsTable::LlmTurns => "llm_turns",
            AnalyticsTable::ToolCalls => "tool_calls",
            AnalyticsTable::EgressEvents => "egress_events",
            AnalyticsTable::Approvals => "approvals",
            AnalyticsTable::AuditCheckpoints => "audit_checkpoints",
        }
    }

    /// The table for a stored name; `None` for any other text.
    pub fn parse(name: &str) -> Option<AnalyticsTable> {
        AnalyticsTable::ALL
            .iter()
            .copied()
            .find(|t| t.as_str() == name)
    }
}

impl std::fmt::Display for AnalyticsTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One outbox row before insert (spec 08 §14.3; spec 13 §6.7 columns). Rows never contain prompt or completion
/// text and are scrubbed before insert.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutboxRecord {
    /// From the injected `IdGen`; `telemetry_outbox.event_id` (UNIQUE, the ClickHouse dedupe column).
    pub event_id: Uuid,
    /// `None` for daemon-wide rows (unauthenticated egress).
    pub workspace_id: Option<WorkspaceId>,
    pub target: AnalyticsTable,
    /// `turn_id` / `call_id` / `event_id` / `approval_id` / `chain_id`; `telemetry_outbox.entity_id`.
    pub entity_id: Uuid,
    /// The row struct serialised; `telemetry_outbox.row`, a JSON object.
    pub row: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_names_are_the_target_check_values() {
        let names: Vec<&str> = AnalyticsTable::ALL.iter().map(|t| t.as_str()).collect();
        // spec 13 §6.7: CHECK (target IN ('llm_turns','tool_calls','egress_events','approvals','audit_checkpoints'))
        assert_eq!(
            names,
            [
                "llm_turns",
                "tool_calls",
                "egress_events",
                "approvals",
                "audit_checkpoints"
            ]
        );
        for t in AnalyticsTable::ALL {
            assert_eq!(serde_json::to_value(t).unwrap(), json!(t.as_str()));
            assert_eq!(
                serde_json::from_value::<AnalyticsTable>(json!(t.as_str())).unwrap(),
                *t
            );
            assert_eq!(AnalyticsTable::parse(t.as_str()), Some(*t));
            assert_eq!(t.to_string(), t.as_str());
        }
        assert_eq!(AnalyticsTable::parse("otel_traces"), None);
    }

    #[test]
    fn record_round_trips() {
        let rec = OutboxRecord {
            event_id: Uuid::from_u128(1),
            workspace_id: Some(WorkspaceId::from(Uuid::from_u128(2))),
            target: AnalyticsTable::LlmTurns,
            entity_id: Uuid::from_u128(3),
            row: json!({"turn_id": "x", "input_tokens": 10}),
        };
        let v = serde_json::to_value(&rec).unwrap();
        assert_eq!(v["target"], json!("llm_turns"));
        assert_eq!(
            v["workspace_id"],
            json!("00000000-0000-0000-0000-000000000002")
        );
        assert_eq!(serde_json::from_value::<OutboxRecord>(v).unwrap(), rec);
        let daemon_wide = OutboxRecord {
            workspace_id: None,
            target: AnalyticsTable::EgressEvents,
            ..rec
        };
        let v = serde_json::to_value(&daemon_wide).unwrap();
        assert_eq!(v["workspace_id"], serde_json::Value::Null);
        assert_eq!(
            serde_json::from_value::<OutboxRecord>(v).unwrap(),
            daemon_wide
        );
    }
}
