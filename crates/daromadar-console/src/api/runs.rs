//! `/api/v1/runs` (spec 09 §7.2): create, list, show, transcript, tool calls, usage, cancel, resume, answer.

use crate::http::errors::ApiFailure;
use crate::http::extract::{JsonBody, OptJsonBody, PathId, limit, opt_value, page, query};
use crate::services::{Caller, ConsoleState, RunQuery};
use crate::wire::{
    AnswerRequest, CancelRequest, CreateRun, MAX_PAGE_LIMIT, Page, RunDetail, RunSummary, RunUsage,
    ToolCallView, TranscriptPage,
};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use daromadar_types::RunId;
use serde::Deserialize;

/// The longest `Idempotency-Key` (spec 09 §7.1).
pub(crate) const MAX_IDEMPOTENCY_KEY_LEN: usize = 64;

/// The default `?limit=` of the transcript route.
pub(crate) const TRANSCRIPT_DEFAULT_LIMIT: u32 = 200;

type ApiResult<T> = Result<T, ApiFailure>;

/// The `Idempotency-Key` header: 1–64 characters of `[A-Za-z0-9_-]`, or absent.
fn idempotency_key(headers: &HeaderMap) -> ApiResult<Option<String>> {
    let Some(value) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    let invalid = || {
        ApiFailure::validation(
            "idempotency_key",
            "1 to 64 characters of A-Z, a-z, 0-9, _ and -",
        )
    };
    let key = value.to_str().map_err(|_| invalid())?;
    let ok = (1..=MAX_IDEMPOTENCY_KEY_LEN).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    ok.then(|| Some(key.to_owned())).ok_or_else(invalid)
}

/// `POST /api/v1/runs`: 201 for a new run, 200 for a repeat of the same `Idempotency-Key`.
pub(crate) async fn create(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<CreateRun>,
) -> ApiResult<Response> {
    let key = idempotency_key(&headers)?;
    let (summary, created) = s.svc.runs.create(&caller, req, key).await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(summary)).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    status: Option<String>,
    origin: Option<String>,
    provider: Option<String>,
    since_ms: Option<String>,
    limit: Option<String>,
    cursor: Option<String>,
}

/// `GET /api/v1/runs`.
pub(crate) async fn list(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    uri: Uri,
) -> ApiResult<Json<Page<RunSummary>>> {
    let q: ListQuery = query(&uri)?;
    let rq = RunQuery {
        status: opt_value(q.status, "status")?,
        origin: opt_value(q.origin, "origin")?,
        provider: opt_value(q.provider, "provider")?,
        since_ms: opt_value(q.since_ms, "since_ms")?,
        page: page(q.limit, q.cursor)?,
    };
    Ok(Json(s.svc.runs.list(&caller, rq).await?))
}

/// `GET /api/v1/runs/{run_id}`; notifications are newest first, at most 100 (spec 09 §7.3).
pub(crate) async fn get(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(run): PathId<RunId>,
) -> ApiResult<Json<RunDetail>> {
    let mut detail = s.svc.runs.get(&caller, run).await?;
    detail.normalise_notifications();
    Ok(Json(detail))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TranscriptQuery {
    after_seq: Option<String>,
    limit: Option<String>,
}

/// `GET /api/v1/runs/{run_id}/transcript?after_seq=0&limit=200`.
pub(crate) async fn transcript(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(run): PathId<RunId>,
    uri: Uri,
) -> ApiResult<Json<TranscriptPage>> {
    let q: TranscriptQuery = query(&uri)?;
    let after_seq = opt_value::<u64>(q.after_seq, "after_seq")?.unwrap_or(0);
    let limit = limit(q.limit, TRANSCRIPT_DEFAULT_LIMIT, MAX_PAGE_LIMIT)?;
    let items = s
        .svc
        .runs
        .transcript(&caller, run, after_seq, limit)
        .await?;
    let next_after_seq = items.last().map_or(after_seq, |e| e.seq);
    Ok(Json(TranscriptPage {
        items,
        next_after_seq,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    limit: Option<String>,
    cursor: Option<String>,
}

/// `GET /api/v1/runs/{run_id}/tool-calls`.
pub(crate) async fn tool_calls(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(run): PathId<RunId>,
    uri: Uri,
) -> ApiResult<Json<Page<ToolCallView>>> {
    let q: PageQuery = query(&uri)?;
    Ok(Json(
        s.svc
            .runs
            .tool_calls(&caller, run, page(q.limit, q.cursor)?)
            .await?,
    ))
}

/// `GET /api/v1/runs/{run_id}/usage`.
pub(crate) async fn usage(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(run): PathId<RunId>,
) -> ApiResult<Json<RunUsage>> {
    Ok(Json(s.svc.runs.usage(&caller, run).await?))
}

/// `POST /api/v1/runs/{run_id}/cancel`: 202 with the run.
pub(crate) async fn cancel(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(run): PathId<RunId>,
    OptJsonBody(req): OptJsonBody<CancelRequest>,
) -> ApiResult<(StatusCode, Json<RunSummary>)> {
    let summary = s
        .svc
        .runs
        .cancel(&caller, run, req.reason, req.with_schedules)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(summary)))
}

/// `POST /api/v1/runs/{run_id}/resume`: 202 with the run; 409 `not_resumable` (spec 12 §3.3).
pub(crate) async fn resume(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(run): PathId<RunId>,
    OptJsonBody(_): OptJsonBody<Empty>,
) -> ApiResult<(StatusCode, Json<RunSummary>)> {
    let summary = s.svc.runs.resume(&caller, run).await?;
    Ok((StatusCode::ACCEPTED, Json(summary)))
}

/// The body of a route that takes none: empty, or `{}`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}

/// `POST /api/v1/runs/{run_id}/answer`: 202; 409 `no_open_question` (spec 12 §8.1).
pub(crate) async fn answer(
    State(s): State<ConsoleState>,
    caller: axum::Extension<Caller>,
    PathId(run): PathId<RunId>,
    JsonBody(req): JsonBody<AnswerRequest>,
) -> ApiResult<StatusCode> {
    s.svc
        .runs
        .answer(&caller, run, req.question_id, req.text)
        .await?;
    Ok(StatusCode::ACCEPTED)
}
