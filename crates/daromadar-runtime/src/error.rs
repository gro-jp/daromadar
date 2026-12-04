//! [`RuntimeError`] (spec 12 §20) and [`ParseEnumError`].
//!
//! Error strings never contain prompt text, tool arguments, tool output or secret material (spec 12 §20, spec 14
//! INV-02): variants carry ids, fixed names and class names only.

use daromadar_types::control_mac::ControlTable;

use crate::store::StoreError;

/// The errors of the runtime's services (spec 12 §20).
///
/// `Skill` and `InvalidSchedule` of spec 12 §20 join this enum with the skills (`m4-runtime`) and schedules
/// (`m4-vault-wiring`) that produce them; the enum is `#[non_exhaustive]` so that adding them changes no match
/// outside this crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    /// A store call failed (spec 13's [`StoreError`]).
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A zaamin call failed; the text is the engine error's class, never workflow input or output.
    #[error("zaamin: {0}")]
    Engine(String),
    /// The run does not exist (or zaamin retention deleted it).
    #[error("run not found")]
    RunNotFound,
    /// The run is completed, failed or cancelled.
    #[error("run is terminal")]
    RunTerminal,
    /// `RunService::resume` on a run that does not wait on `resume:{n}` (spec 12 §3.3; spec 09: 409
    /// `not_resumable`, CLI exit 6).
    #[error("run is not waiting on a resume")]
    NotResumable,
    /// The caller may not do this (a decision by an actor that is not the enabled owner, INV-08).
    #[error("not authorised")]
    Forbidden,
    /// A control MAC must be signed while the vault is sealed (spec 12 §17.6).
    #[error("vault is sealed")]
    VaultSealed,
    /// A control row failed its integrity check (`load_pinned_skill`, spec 12 §17.6).
    #[error("control row integrity check failed: {0:?}")]
    Integrity(ControlTable),
    /// A finished attempt has no stored `step_result` (spec 12 §10.1 step 4a).
    #[error("finished attempt has no stored step result")]
    StepResultMissing,
    /// A provider failed; the text is the error class name only, never vendor output.
    #[error("provider: {0}")]
    Provider(String),
}

/// A string that is none of an enum's stored values. Names the type and the accepted values; never echoes the input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {type_name}: expected one of {}", .expected.join(", "))]
pub struct ParseEnumError {
    type_name: &'static str,
    expected: &'static [&'static str],
}

impl ParseEnumError {
    pub(crate) const fn new(type_name: &'static str, expected: &'static [&'static str]) -> Self {
        Self {
            type_name,
            expected,
        }
    }

    /// The Rust type name of the enum.
    pub const fn type_name(&self) -> &'static str {
        self.type_name
    }

    /// The accepted stored values, in declaration order.
    pub const fn expected(&self) -> &'static [&'static str] {
        self.expected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_carry_no_free_text() {
        assert_eq!(
            RuntimeError::NotResumable.to_string(),
            "run is not waiting on a resume"
        );
        assert_eq!(RuntimeError::RunNotFound.to_string(), "run not found");
        assert_eq!(RuntimeError::RunTerminal.to_string(), "run is terminal");
        assert_eq!(RuntimeError::Forbidden.to_string(), "not authorised");
        assert_eq!(RuntimeError::VaultSealed.to_string(), "vault is sealed");
        assert_eq!(
            RuntimeError::StepResultMissing.to_string(),
            "finished attempt has no stored step result"
        );
        assert_eq!(
            RuntimeError::Integrity(ControlTable::Skills).to_string(),
            "control row integrity check failed: Skills"
        );
        assert_eq!(
            RuntimeError::Engine("lease_lost".into()).to_string(),
            "zaamin: lease_lost"
        );
        assert_eq!(
            RuntimeError::Provider("timeout".into()).to_string(),
            "provider: timeout"
        );
    }

    #[test]
    fn store_errors_convert_transparently() {
        let err: RuntimeError = StoreError::Unavailable.into();
        assert!(matches!(err, RuntimeError::Store(StoreError::Unavailable)));
        assert_eq!(err.to_string(), "database unavailable");
    }
}
