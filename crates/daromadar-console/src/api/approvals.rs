//! `/api/v1/approvals` (spec 09 §7.2): list, show and decide.
//!
//! The local API token authorises every decision without re-authentication (owner decision D8). Until
//! `m4-policy` an `allow_for_run` or `always_allow_scoped` decision gets 422 `decision_not_offered` naming that
//! milestone, and the service is not called, so nothing is written (spec 09 §7.2, decision 60). A `deny` needs
//! `feedback` (non-null; an empty string is allowed). A second, different decision gets 409 `already_decided`
//! with the winning card in `details.approval`.

use crate::http::errors::ApiFailure;
use crate::http::extract::{JsonBody, PathId, page, path_id, query};
use crate::services::{
    ApprovalFilter, ApprovalQuery, Caller, ConflictKind, ConsoleState, ServiceError,
};
use crate::wire::{
    ApprovalView, DecisionKind, DecisionRequest, DecisionResult, Page,
    RUN_AND_ALWAYS_DECISIONS_MILESTONE,
};
use axum::Json;
use axum::extract::State;
use axum::http::Uri;
use daromadar_types::ApprovalId;
use serde::Deserialize;

type ApiResult<T> = Result<T, ApiFailure>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    state: Option<String>,
    run_id: Option<String>,
    limit: Option<String>,
    cursor: Option<String>,
}

/// `GET /api/v1/approvals?state=pending|decided|all&run_id=&limit=&cursor=` (default `pending`).
pub(crate) async fn list(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    uri: Uri,
) -> ApiResult<Json<Page<ApprovalView>>> {
    let q: ListQuery = query(&uri)?;
    let state = match q.state.as_deref() {
        None | Some("pending") => ApprovalFilter::Pending,
        Some("decided") => ApprovalFilter::Decided,
        Some("all") => ApprovalFilter::All,
        Some(_) => return Err(ApiFailure::validation("state", "pending, decided or all")),
    };
    let run_id = q.run_id.map(|r| path_id(&r, "run_id")).transpose()?;
    let aq = ApprovalQuery {
        state,
        run_id,
        page: page(q.limit, q.cursor)?,
    };
    Ok(Json(s.svc.approvals.list(&caller, aq).await?))
}

/// `GET /api/v1/approvals/{approval_id}`.
pub(crate) async fn get(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(id): PathId<ApprovalId>,
) -> ApiResult<Json<ApprovalView>> {
    Ok(Json(s.svc.approvals.get(&caller, id).await?))
}

/// `POST /api/v1/approvals/{approval_id}/decision`.
pub(crate) async fn decide(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(id): PathId<ApprovalId>,
    JsonBody(req): JsonBody<DecisionRequest>,
) -> ApiResult<Json<DecisionResult>> {
    if !req.decision.offered() {
        return Err(ApiFailure::decision_not_offered(
            RUN_AND_ALWAYS_DECISIONS_MILESTONE,
        ));
    }
    if req.decision == DecisionKind::Deny && req.feedback.is_none() {
        return Err(ApiFailure::validation("feedback", "required for deny"));
    }
    match s.svc.approvals.decide(&caller, id, req).await {
        Ok(result) => Ok(Json(result)),
        Err(ServiceError::Conflict(ConflictKind::AlreadyDecided)) => {
            let mut failure =
                ApiFailure::from(ServiceError::Conflict(ConflictKind::AlreadyDecided));
            if let Ok(winner) = s.svc.approvals.get(&caller, id).await
                && let Ok(card) = serde_json::to_value(winner)
            {
                failure.0.details.insert("approval".to_owned(), card);
            }
            Err(failure)
        }
        Err(e) => Err(e.into()),
    }
}
