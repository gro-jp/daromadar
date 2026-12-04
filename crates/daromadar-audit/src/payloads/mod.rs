//! Typed payload structs of the audit events that M2 emits (spec 08 §4; §3.4 "By milestone").
//!
//! Each struct is named like its [`crate::AuditEvent`] variant, the CamelCase of its `event_type` without dots, has
//! exactly the fields of its §4 row and is `#[serde(deny_unknown_fields)]`. Optional fields (`?` in §4) are omitted
//! from the JSON when absent. Value lists that spec 08 states inline are enums of [`common`]; vocabularies another
//! spec owns (run statuses, `reason_code`, error classes) are strings the emitter takes from that spec's own enum.
//! The conditional rules of a row (a field allowed or required only with another value) are checked by
//! [`PayloadRules::check`], which [`crate::AuditEvent::payload_json`] runs before it serialises.
//!
//! The event types that later milestones emit have no struct yet: a struct lands with the first emitter of its
//! event (spec 08 §3.4), while [`crate::EVENT_TYPES`] already lists every §4 row.

pub mod approvals;
pub mod audit;
pub mod calls;
pub mod common;
pub mod providers;
pub mod runs;
pub mod turns;

pub use approvals::*;
pub use audit::*;
pub use calls::*;
pub use common::*;
pub use providers::*;
pub use runs::*;
pub use turns::*;

use crate::AuditError;

/// The conditional rules of one §4 row. The default has none.
pub trait PayloadRules {
    /// `Err(PayloadNotCanonical(rule))` when a field is present, absent or valued against its row's rule.
    fn check(&self) -> Result<(), AuditError> {
        Ok(())
    }
}

/// Returns `Err(PayloadNotCanonical(rule))` unless `ok`.
pub(crate) fn rule(ok: bool, rule: &'static str) -> Result<(), AuditError> {
    if ok {
        Ok(())
    } else {
        Err(AuditError::PayloadNotCanonical(rule))
    }
}
