//! Error kinds used to map crate errors to API statuses: `ErrorKind`, `HasErrorKind` (spec 00 §11.3).
//!
//! Every daromadar crate has its own `thiserror` error enum. At API boundaries (console, `/api/v1`,
//! CLI exit codes) those errors are reduced to one [`ErrorKind`] through [`HasErrorKind`], so the
//! status mapping lives in one place. Engines do not use `ErrorKind`; daromadar crates map engine
//! errors at their boundary. Error messages never contain secret material, prompt text or tool
//! output; secrets are named only by `vault://` handle.

string_enum! {
    /// The coarse class of a failure, used for API status mapping.
    ///
    /// ```
    /// use daromadar_types::ErrorKind;
    /// assert_eq!(ErrorKind::QuotaExhausted.as_str(), "quota_exhausted");
    /// assert_eq!("not_found".parse::<ErrorKind>().unwrap(), ErrorKind::NotFound);
    /// ```
    #[non_exhaustive]
    pub enum ErrorKind {
        /// The request is malformed or violates a validation rule.
        InvalidInput => "invalid_input",
        /// The named object does not exist (or is not visible to the caller).
        NotFound => "not_found",
        /// The request conflicts with the current state (duplicate, stale version, wrong state).
        Conflict => "conflict",
        /// The caller is not authenticated.
        Unauthenticated => "unauthenticated",
        /// The caller is authenticated but not allowed to do this.
        PermissionDenied => "permission_denied",
        /// The vault is sealed, so the operation cannot run now.
        Sealed => "sealed",
        /// A quota or budget is used up.
        QuotaExhausted => "quota_exhausted",
        /// A dependency (database, container runtime, provider) is unreachable.
        Unavailable => "unavailable",
        /// The operation did not finish in time.
        Timeout => "timeout",
        /// The operation may or may not have taken effect.
        Indeterminate => "indeterminate",
        /// A defect or an unexpected internal failure.
        Internal => "internal",
    }
}

/// Implemented by every daromadar error type that crosses an API boundary.
pub trait HasErrorKind {
    /// The class of this error.
    fn kind(&self) -> ErrorKind;
}

impl HasErrorKind for ErrorKind {
    fn kind(&self) -> ErrorKind {
        *self
    }
}

/// A string that names no variant of one of the stored-as-text enums (such as [`crate::TrustLevel`]).
///
/// The message names the type and lists the accepted values; it never echoes the rejected input.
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

    /// The Rust type name of the enum that failed to parse.
    pub const fn type_name(&self) -> &'static str {
        self.type_name
    }

    /// The strings the enum accepts.
    pub const fn expected(&self) -> &'static [&'static str] {
        self.expected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        assert_eq!(ErrorKind::ALL.len(), 11);
        for (kind, name) in ErrorKind::ALL.iter().zip(ErrorKind::NAMES) {
            assert_eq!(kind.as_str(), *name);
            assert_eq!(kind.to_string(), *name);
            assert_eq!(name.parse::<ErrorKind>().unwrap(), *kind);
            assert_eq!(kind.kind(), *kind);
        }
    }

    #[test]
    fn parse_error_lists_values() {
        let err = "nope".parse::<ErrorKind>().unwrap_err();
        assert_eq!(err.type_name(), "ErrorKind");
        assert_eq!(err.expected(), ErrorKind::NAMES);
        let msg = err.to_string();
        assert!(msg.starts_with("invalid ErrorKind: expected one of invalid_input, not_found"));
        assert!(!msg.contains("nope"));
    }

    #[test]
    fn serde_as_string() {
        let json = serde_json::to_string(&ErrorKind::PermissionDenied).unwrap();
        assert_eq!(json, "\"permission_denied\"");
        let back: ErrorKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ErrorKind::PermissionDenied);
        assert!(serde_json::from_str::<ErrorKind>("\"bogus\"").is_err());
        assert!(serde_json::from_str::<ErrorKind>("3").is_err());
    }
}
