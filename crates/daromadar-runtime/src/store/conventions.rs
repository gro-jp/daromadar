//! Values and names that spec 13 leaves to the implementation and that every `ControlStore`, and the code that
//! builds its inputs, must use alike: the fixed column values `bootstrap_workspace` writes, the content shapes the
//! transcript methods write or read, and the names of the input rules a store refuses with
//! `StoreError::Constraint` although no constraint of the DDL carries them.
//!
//! `MemControlStore` uses them; `PgControlStore` and the context builder take them from here, so the stores agree
//! byte for byte. The ones no spec names yet (the display name, the receipts key and the three rule names) are
//! reported as spec gaps to be written back into spec 13 §12 and spec 12 §11.5.

use serde_json::{Value, json};

/// `actors.handle` of the workspace owner (spec 13 §6.1: `owner` and `daemon` in v1).
pub const OWNER_HANDLE: &str = "owner";

/// `actors.handle` of the workspace's daemon actor (spec 13 §6.1).
pub const DAEMON_HANDLE: &str = "daemon";

/// `actors.display_name` of the daemon actor that `bootstrap_workspace` creates; the input names only the owner's.
pub const DAEMON_DISPLAY_NAME: &str = "daemon";

/// The key of a `turn_input` row's content under which spec 12 §11.5 keeps the reported receipts, as a list of
/// `{ "call_id": "<uuid>", "line": "<kind>" }` objects. The context builder writes it; `put_turn_input` reads it
/// only to report a stored row's receipts again after a `not_started` attempt (spec 13 §12).
pub const TURN_INPUT_RECEIPTS_KEY: &str = "receipts";

/// The input rule of `create_run` that refuses a `NewRun` naming a parent run or a schedule with
/// `TaintSource::None`: such a run would be a derived run started untainted (spec 12 §3.3, spec 14 INV-10).
pub const RUNS_TAINT_SOURCE_RULE: &str = "runs_taint_source";

/// The input rule of `put_turn_input`: the message is of kind `turn_input` and names no other `turn_no`.
pub const PUT_TURN_INPUT_RULE: &str = "put_turn_input";

/// The input rule of `put_summary`: the message is of kind `summary`.
pub const PUT_SUMMARY_RULE: &str = "put_summary";

/// The content a redacted `messages` row gets (spec 12 §12: "`[redacted: <reason>]`"), as the JSON object spec
/// 13's `messages_content_check` requires: `{"text": "[redacted: <reason>]"}`.
pub fn redacted_content(reason: &str) -> Value {
    json!({ "text": format!("[redacted: {reason}]") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_content_is_a_text_object() {
        assert_eq!(
            redacted_content("personal_data"),
            json!({"text": "[redacted: personal_data]"})
        );
    }
}
