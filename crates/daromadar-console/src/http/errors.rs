//! Error answers of `/api/v1` (spec 09 §7.1): the mapping from [`ServiceError`] and the layer errors to a status
//! and the `{"error": {...}}` body. The message is the code's fixed text; details hold only ids, codes and field
//! names, never a request value (spec 00 §11.3).

use crate::services::ServiceError;
use crate::wire::{ApiError, ErrorCode, ErrorEnvelope};
use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// An error answer: a code, its details and the status of spec 09 §7.1.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ApiFailure(pub(crate) ApiError);

impl ApiFailure {
    /// An answer of `code` without details.
    pub(crate) fn code(code: ErrorCode) -> Self {
        Self(ApiError::new(code))
    }

    /// 401 `unauthenticated`.
    pub(crate) fn unauthenticated() -> Self {
        Self::code(ErrorCode::Unauthenticated)
    }

    /// 422 `validation_failed` naming `field`, with a fixed `reason`.
    pub(crate) fn validation(field: &'static str, reason: &'static str) -> Self {
        Self(
            ApiError::new(ErrorCode::ValidationFailed)
                .with_detail("field", field)
                .with_detail("reason", reason),
        )
    }

    /// 422 `decision_not_offered` naming the milestone that builds the decision (spec 09 §7.2).
    pub(crate) fn decision_not_offered(milestone: &'static str) -> Self {
        Self(ApiError::new(ErrorCode::DecisionNotOffered).with_detail("milestone", milestone))
    }

    /// The HTTP status of the code.
    pub(crate) fn status(&self) -> StatusCode {
        let code = self.0.error_code().unwrap_or(ErrorCode::Internal);
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

impl From<ServiceError> for ApiFailure {
    fn from(e: ServiceError) -> Self {
        let api = match e {
            ServiceError::NotFound => ApiError::new(ErrorCode::NotFound),
            ServiceError::Conflict(kind) => {
                ApiError::new(ErrorCode::Conflict).with_detail("kind", kind.as_str())
            }
            ServiceError::Expired => ApiError::new(ErrorCode::Expired),
            ServiceError::Validation { field, reason } => {
                return Self::validation(field, reason);
            }
            ServiceError::VaultSealed => ApiError::new(ErrorCode::VaultSealed),
            ServiceError::PolicyDenied { rule_id } => {
                ApiError::new(ErrorCode::PolicyDenied).with_detail("rule_id", rule_id)
            }
            ServiceError::ReauthRequired => ApiError::new(ErrorCode::ReauthRequired),
            ServiceError::VerifyFailed => ApiError::new(ErrorCode::VerifyFailed),
            ServiceError::Unavailable(dep) => {
                ApiError::new(ErrorCode::Unavailable).with_detail("dependency", dep.as_str())
            }
            ServiceError::Internal { error_id } => {
                let mut api = ApiError::new(ErrorCode::Internal);
                api.error_id = Some(error_id);
                api
            }
        };
        Self(api)
    }
}

impl IntoResponse for ApiFailure {
    fn into_response(self) -> Response {
        let status = self.status();
        let unauthenticated = status == StatusCode::UNAUTHORIZED;
        let mut response = (status, Json(ErrorEnvelope { error: self.0 })).into_response();
        if unauthenticated {
            // RFC 9110 §15.5.2; no realm and no resource metadata (spec 14 INV-15).
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{ConflictKind, Dependency};
    use serde_json::json;

    #[test]
    fn service_errors_map_to_spec_codes() {
        let check = |err: ServiceError, status: u16, code: &str, details: serde_json::Value| {
            let f = ApiFailure::from(err.clone());
            assert_eq!(f.status().as_u16(), status, "{err:?}");
            let v = serde_json::to_value(&f.0).unwrap();
            assert_eq!(
                (v["code"].as_str(), &v["details"]),
                (Some(code), &details),
                "{err:?}"
            );
            assert_eq!(v["message"], f.0.error_code().unwrap().message());
        };
        let validation = ServiceError::Validation {
            field: "prompt",
            reason: "empty",
        };
        check(ServiceError::NotFound, 404, "not_found", json!({}));
        check(
            ServiceError::Conflict(ConflictKind::NotResumable),
            409,
            "conflict",
            json!({"kind": "not_resumable"}),
        );
        check(ServiceError::Expired, 410, "expired", json!({}));
        check(
            validation,
            422,
            "validation_failed",
            json!({"field": "prompt", "reason": "empty"}),
        );
        check(ServiceError::VaultSealed, 423, "vault_sealed", json!({}));
        let denied = ServiceError::PolicyDenied {
            rule_id: Some("guard-x".into()),
        };
        check(denied, 403, "policy_denied", json!({"rule_id": "guard-x"}));
        check(
            ServiceError::ReauthRequired,
            401,
            "reauth_required",
            json!({}),
        );
        check(ServiceError::VerifyFailed, 409, "verify_failed", json!({}));
        let down = ServiceError::Unavailable(Dependency::Postgres);
        check(down, 503, "unavailable", json!({"dependency": "postgres"}));
        check(
            ServiceError::Internal {
                error_id: "e-1".into(),
            },
            500,
            "internal",
            json!({}),
        );
        let internal = ApiFailure::from(ServiceError::Internal {
            error_id: "e-1".into(),
        });
        assert_eq!(internal.0.error_id.as_deref(), Some("e-1"));
        let unknown = ApiFailure(ApiError {
            code: "teapot".into(),
            message: String::new(),
            error_id: None,
            details: serde_json::Map::new(),
        });
        assert_eq!(unknown.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn unauthenticated_carries_bearer_challenge() {
        let r = ApiFailure::unauthenticated().into_response();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(r.headers()[header::WWW_AUTHENTICATE], "Bearer");
        let r = ApiFailure::from(ServiceError::NotFound).into_response();
        assert!(r.headers().get(header::WWW_AUTHENTICATE).is_none());
    }
}
