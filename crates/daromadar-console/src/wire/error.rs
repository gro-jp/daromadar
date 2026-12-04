//! The `/api/v1` error body and its codes (spec 09 §7.1).
//!
//! Every error answer is `{"error": {"code", "message", "error_id", "details"}}`. `message` is a fixed text per
//! code: no request value, secret or prompt text ever reaches it (spec 00 §11.3). Clients map `code` to their
//! own behaviour (the CLI to its exit codes, spec 09 §9.2) and treat an unknown code as `internal`.

use serde::{Deserialize, Serialize};

/// The error codes of spec 09 §7.1.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// 401: missing, invalid, revoked or expired token.
    Unauthenticated,
    /// 401: a sensitive action without fresh re-authentication.
    ReauthRequired,
    /// 403: HTML routes only.
    CsrfFailed,
    /// 403: HTML routes only.
    ForbiddenOrigin,
    /// 404: includes objects of another workspace.
    NotFound,
    /// 409: `details.kind` names the conflict.
    Conflict,
    /// 409: `audit acknowledge --restore` refused.
    VerifyFailed,
    /// 410: the approval expired.
    Expired,
    /// 415: the body is not JSON.
    UnsupportedMediaType,
    /// 422: `details.field` names the field.
    ValidationFailed,
    /// 422: a decision kind this build does not offer yet; `details.milestone` names when it arrives.
    DecisionNotOffered,
    /// 423: the vault is sealed.
    VaultSealed,
    /// 403: the owner's policy forbids it.
    PolicyDenied,
    /// 429: a throttle.
    RateLimited,
    /// 413: the body is larger than `console.max_body_size`.
    PayloadTooLarge,
    /// 503: `details.dependency` names what is down.
    Unavailable,
    /// 500: details only in the daemon log under `error_id`.
    Internal,
}

impl ErrorCode {
    /// Every code, in the order of spec 09 §7.1.
    pub const ALL: [ErrorCode; 17] = [
        ErrorCode::Unauthenticated,
        ErrorCode::ReauthRequired,
        ErrorCode::CsrfFailed,
        ErrorCode::ForbiddenOrigin,
        ErrorCode::NotFound,
        ErrorCode::Conflict,
        ErrorCode::VerifyFailed,
        ErrorCode::Expired,
        ErrorCode::UnsupportedMediaType,
        ErrorCode::ValidationFailed,
        ErrorCode::DecisionNotOffered,
        ErrorCode::VaultSealed,
        ErrorCode::PolicyDenied,
        ErrorCode::RateLimited,
        ErrorCode::PayloadTooLarge,
        ErrorCode::Unavailable,
        ErrorCode::Internal,
    ];

    /// The wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Unauthenticated => "unauthenticated",
            ErrorCode::ReauthRequired => "reauth_required",
            ErrorCode::CsrfFailed => "csrf_failed",
            ErrorCode::ForbiddenOrigin => "forbidden_origin",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Conflict => "conflict",
            ErrorCode::VerifyFailed => "verify_failed",
            ErrorCode::Expired => "expired",
            ErrorCode::UnsupportedMediaType => "unsupported_media_type",
            ErrorCode::ValidationFailed => "validation_failed",
            ErrorCode::DecisionNotOffered => "decision_not_offered",
            ErrorCode::VaultSealed => "vault_sealed",
            ErrorCode::PolicyDenied => "policy_denied",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::PayloadTooLarge => "payload_too_large",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::Internal => "internal",
        }
    }

    /// The code for a wire string, `None` for one this crate does not know.
    pub fn parse(text: &str) -> Option<ErrorCode> {
        ErrorCode::ALL.into_iter().find(|c| c.as_str() == text)
    }

    /// The HTTP status of spec 09 §7.1.
    pub const fn http_status(self) -> u16 {
        match self {
            ErrorCode::Unauthenticated | ErrorCode::ReauthRequired => 401,
            ErrorCode::CsrfFailed | ErrorCode::ForbiddenOrigin | ErrorCode::PolicyDenied => 403,
            ErrorCode::NotFound => 404,
            ErrorCode::Conflict | ErrorCode::VerifyFailed => 409,
            ErrorCode::Expired => 410,
            ErrorCode::PayloadTooLarge => 413,
            ErrorCode::UnsupportedMediaType => 415,
            ErrorCode::ValidationFailed | ErrorCode::DecisionNotOffered => 422,
            ErrorCode::VaultSealed => 423,
            ErrorCode::RateLimited => 429,
            ErrorCode::Internal => 500,
            ErrorCode::Unavailable => 503,
        }
    }

    /// The fixed message of the code.
    pub const fn message(self) -> &'static str {
        match self {
            ErrorCode::Unauthenticated => "authentication required",
            ErrorCode::ReauthRequired => "re-authentication required",
            ErrorCode::CsrfFailed => "CSRF check failed",
            ErrorCode::ForbiddenOrigin => "origin not allowed",
            ErrorCode::NotFound => "not found",
            ErrorCode::Conflict => "conflict",
            ErrorCode::VerifyFailed => "verification failed",
            ErrorCode::Expired => "expired",
            ErrorCode::UnsupportedMediaType => "the request body must be application/json",
            ErrorCode::ValidationFailed => "validation failed",
            ErrorCode::DecisionNotOffered => {
                "this decision is not offered yet; it arrives with milestone m4-policy"
            }
            ErrorCode::VaultSealed => "the vault is sealed",
            ErrorCode::PolicyDenied => "denied by policy",
            ErrorCode::RateLimited => "too many attempts; try again later",
            ErrorCode::PayloadTooLarge => "the request body is too large",
            ErrorCode::Unavailable => "a dependency is unavailable",
            ErrorCode::Internal => "internal error",
        }
    }
}

/// The inner object of an error answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// One of [`ErrorCode`]'s strings (kept a string so a newer daemon's code still parses).
    pub code: String,
    /// The fixed text of the code.
    pub message: String,
    /// The id under which the daemon logged details, for `internal`.
    pub error_id: Option<String>,
    /// Code-specific details: `kind`, `field`, `reason`, `milestone`, `dependency`, `rule_id`, `approval`.
    #[serde(default)]
    pub details: serde_json::Map<String, serde_json::Value>,
}

impl ApiError {
    /// An error of `code` with its fixed message and no details.
    pub fn new(code: ErrorCode) -> Self {
        Self {
            code: code.as_str().to_owned(),
            message: code.message().to_owned(),
            error_id: None,
            details: serde_json::Map::new(),
        }
    }

    /// Adds one detail.
    pub fn with_detail(mut self, key: &str, value: impl Into<serde_json::Value>) -> Self {
        self.details.insert(key.to_owned(), value.into());
        self
    }

    /// The known code, `None` for an unknown string.
    pub fn error_code(&self) -> Option<ErrorCode> {
        ErrorCode::parse(&self.code)
    }
}

/// The whole error answer, `{"error": {...}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEnvelope {
    /// The error.
    pub error: ApiError,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codes_statuses_and_round_trip() {
        let pairs: Vec<_> = ErrorCode::ALL
            .iter()
            .map(|c| format!("{}:{}", c.as_str(), c.http_status()))
            .collect();
        assert_eq!(
            pairs.join(" "),
            "unauthenticated:401 reauth_required:401 csrf_failed:403 forbidden_origin:403 not_found:404 \
             conflict:409 verify_failed:409 expired:410 unsupported_media_type:415 validation_failed:422 \
             decision_not_offered:422 vault_sealed:423 policy_denied:403 rate_limited:429 \
             payload_too_large:413 unavailable:503 internal:500"
        );
        for c in ErrorCode::ALL {
            assert_eq!(ErrorCode::parse(c.as_str()), Some(c));
            assert!(!c.message().is_empty());
        }
        assert_eq!(ErrorCode::parse("teapot"), None);
        let env = ErrorEnvelope {
            error: ApiError::new(ErrorCode::Conflict).with_detail("kind", "not_resumable"),
        };
        let v = serde_json::to_value(&env).unwrap();
        assert_eq!(
            v,
            json!({"error": {"code": "conflict", "message": "conflict", "error_id": null,
                             "details": {"kind": "not_resumable"}}})
        );
        let back: ErrorEnvelope = serde_json::from_value(v).unwrap();
        assert_eq!(back.error.error_code(), Some(ErrorCode::Conflict));
    }
}
