//! Tool risk classes: `ToolClass` (spec 00 §2 row 17, spec 16 §5.2, spec 12 call states).

string_enum! {
    /// How a tool call may be retried after a crash (spec 12 call ledger, spec 16 §5.2).
    /// Stored as `read`, `idempotent_write`, `effect` (spec 13 `tool_calls.tool_class`).
    ///
    /// ```
    /// use daromadar_types::ToolClass;
    /// assert!(ToolClass::Effect.is_at_most_once());
    /// assert_eq!(ToolClass::IdempotentWrite.as_str(), "idempotent_write");
    /// ```
    pub enum ToolClass {
        /// Changes nothing; safe to run again.
        Read => "read",
        /// Changes state, but running it twice has the same effect as once.
        IdempotentWrite => "idempotent_write",
        /// Has an external effect that must happen at most once; its `executing` marker commits first.
        Effect => "effect",
    }
}

impl ToolClass {
    /// `true` for [`ToolClass::Effect`]: never re-executed automatically after a crash.
    pub const fn is_at_most_once(self) -> bool {
        matches!(self, ToolClass::Effect)
    }

    /// `true` for the classes that change state (`IdempotentWrite`, `Effect`).
    pub const fn writes(self) -> bool {
        !matches!(self, ToolClass::Read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_names_match_spec_13_check_list() {
        assert_eq!(ToolClass::NAMES, ["read", "idempotent_write", "effect"]);
    }

    #[test]
    fn class_predicates() {
        assert!(!ToolClass::Read.writes());
        assert!(ToolClass::IdempotentWrite.writes());
        assert!(ToolClass::Effect.writes());
        assert!(!ToolClass::IdempotentWrite.is_at_most_once());
    }
}
