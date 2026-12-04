//! Request parsing for `/api/v1`: JSON bodies, query strings and path ids.
//!
//! Every rejection is a fixed code with a field name; no serde or URL-decoder message is passed on, because those
//! quote the submitted text (spec 00 §11.3, spec 09 test 28).

use super::errors::ApiFailure;
use crate::services::PageReq;
use crate::wire::{DEFAULT_PAGE_LIMIT, ErrorCode, MAX_CURSOR_LEN, MAX_PAGE_LIMIT};
use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use serde::de::DeserializeOwned;
use std::str::FromStr;

/// `true` when the `Content-Type` is `application/json`, parameters allowed.
pub(crate) fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

/// `true` when the request announces a body: a non-zero `Content-Length`, chunked transfer or a content type.
pub(crate) fn has_body(headers: &HeaderMap) -> bool {
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() != "0");
    length
        || headers.contains_key(header::TRANSFER_ENCODING)
        || headers.contains_key(header::CONTENT_TYPE)
}

/// Reads the body under the router's `DefaultBodyLimit`; 413 when it is too large.
async fn read_body<S: Send + Sync>(req: Request, state: &S) -> Result<Bytes, ApiFailure> {
    let json = is_json(req.headers());
    if has_body(req.headers()) && !json {
        return Err(ApiFailure::code(ErrorCode::UnsupportedMediaType));
    }
    let bytes = Bytes::from_request(req, state).await.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiFailure::code(ErrorCode::PayloadTooLarge)
        } else {
            ApiFailure::validation("body", "the body could not be read")
        }
    })?;
    // A body that arrived without announcing itself (no length, no type) still needs the JSON type.
    if !bytes.is_empty() && !json {
        return Err(ApiFailure::code(ErrorCode::UnsupportedMediaType));
    }
    Ok(bytes)
}

fn parse_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiFailure> {
    serde_json::from_slice(bytes)
        .map_err(|_| ApiFailure::validation("body", "not a valid request body"))
}

/// A required JSON body (415 for another content type, 413 above the cap, 422 for an empty or invalid body).
#[derive(Debug)]
pub(crate) struct JsonBody<T>(pub(crate) T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for JsonBody<T> {
    type Rejection = ApiFailure;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = read_body(req, state).await?;
        if bytes.is_empty() {
            return Err(ApiFailure::validation("body", "a JSON body is required"));
        }
        parse_json(&bytes).map(JsonBody)
    }
}

/// An optional JSON body: an empty body is `T::default()`.
#[derive(Debug)]
pub(crate) struct OptJsonBody<T>(pub(crate) T);

impl<T: DeserializeOwned + Default, S: Send + Sync> FromRequest<S> for OptJsonBody<T> {
    type Rejection = ApiFailure;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = read_body(req, state).await?;
        if bytes.is_empty() {
            return Ok(OptJsonBody(T::default()));
        }
        parse_json(&bytes).map(OptJsonBody)
    }
}

/// Decodes the request's query string into `T` (a struct of optional strings that refuses unknown keys).
pub(crate) fn query<T: DeserializeOwned>(uri: &Uri) -> Result<T, ApiFailure> {
    axum::extract::Query::<T>::try_from_uri(uri)
        .map(|q| q.0)
        .map_err(|_| {
            ApiFailure::validation("query", "unknown, repeated or malformed query parameter")
        })
}

/// Parses one optional query value; a bad value is 422 naming `field`.
pub(crate) fn opt_value<T: FromStr>(
    value: Option<String>,
    field: &'static str,
) -> Result<Option<T>, ApiFailure> {
    value
        .map(|v| {
            v.parse::<T>()
                .map_err(|_| ApiFailure::validation(field, "invalid value"))
        })
        .transpose()
}

/// A path id; a malformed one is 422 naming `field`.
pub(crate) fn path_id<T: FromStr>(text: &str, field: &'static str) -> Result<T, ApiFailure> {
    text.parse::<T>()
        .map_err(|_| ApiFailure::validation(field, "not a lowercase hyphenated UUID"))
}

/// The field name of an id type in a route path (`run_id`, `approval_id`).
pub(crate) trait PathField: FromStr {
    /// The `{name}` of the route segment.
    const FIELD: &'static str;
}

impl PathField for daromadar_types::RunId {
    const FIELD: &'static str = "run_id";
}

impl PathField for daromadar_types::ApprovalId {
    const FIELD: &'static str = "approval_id";
}

/// The one id of a route path. Any failure, invalid percent-encoding included, is 422 naming the field, never
/// axum's own rejection text.
#[derive(Debug)]
pub(crate) struct PathId<T>(pub(crate) T);

impl<T: PathField + Send, S: Send + Sync> FromRequestParts<S> for PathId<T> {
    type Rejection = ApiFailure;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(text) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiFailure::validation(T::FIELD, "not a lowercase hyphenated UUID"))?;
        path_id(&text, T::FIELD).map(PathId)
    }
}

/// `?limit=` in `1..=max`, `default` when absent.
pub(crate) fn limit(value: Option<String>, default: u32, max: u32) -> Result<u32, ApiFailure> {
    match opt_value::<u32>(value, "limit")? {
        None => Ok(default),
        Some(n) if (1..=max).contains(&n) => Ok(n),
        Some(_) => Err(ApiFailure::validation("limit", "out of range")),
    }
}

/// `?limit=&cursor=` of a paged list: limit `1..=200` (default 50), cursor opaque base64url of at most 512
/// characters.
pub(crate) fn page(
    limit_value: Option<String>,
    cursor: Option<String>,
) -> Result<PageReq, ApiFailure> {
    let limit = limit(limit_value, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT)?;
    let cursor = match cursor {
        None => None,
        Some(c)
            if !c.is_empty()
                && c.len() <= MAX_CURSOR_LEN
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            Some(c)
        }
        Some(_) => return Err(ApiFailure::validation("cursor", "not a cursor of this API")),
    };
    Ok(PageReq { limit, cursor })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn content_type_and_body_detection() {
        let mut h = HeaderMap::new();
        assert!(!has_body(&h) && !is_json(&h));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        assert!(!has_body(&h));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("12"));
        assert!(has_body(&h));
        for (ct, json) in [
            ("application/json", true),
            ("Application/JSON; charset=utf-8", true),
            ("text/plain", false),
            ("application/x-www-form-urlencoded", false),
            ("application/json-patch+json", false),
        ] {
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
            assert_eq!(is_json(&h), json, "{ct}");
        }
        let mut chunked = HeaderMap::new();
        chunked.insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );
        assert!(has_body(&chunked));
    }

    #[test]
    fn limits_and_cursors() {
        assert_eq!(
            page(None, None).unwrap(),
            PageReq {
                limit: 50,
                cursor: None
            }
        );
        assert_eq!(
            page(Some("200".into()), Some("YQ".into())).unwrap().limit,
            200
        );
        for bad in ["0", "201", "-1", "x"] {
            let e = page(Some(bad.into()), None).unwrap_err();
            assert_eq!(e.0.details["field"], "limit", "{bad}");
        }
        for bad in ["", "a/b", "a=", &"a".repeat(MAX_CURSOR_LEN + 1)] {
            let e = page(None, Some(bad.to_owned())).unwrap_err();
            assert_eq!(e.0.details["field"], "cursor");
        }
        assert_eq!(limit(None, 200, 200).unwrap(), 200);
    }

    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Q {
        a: Option<String>,
    }

    #[test]
    fn query_rejections_name_no_value() {
        let uri = |s: &str| s.parse::<Uri>().unwrap();
        assert_eq!(query::<Q>(&uri("/x?a=1")).unwrap().a.as_deref(), Some("1"));
        assert_eq!(query::<Q>(&uri("/x")).unwrap().a, None);
        assert!(query::<Q>(&uri("/x?a=1&a=2")).is_err(), "repeated key");
        let e = query::<Q>(&uri("/x?SECRETKEY=SECRETVALUE")).unwrap_err();
        let text = serde_json::to_string(&e.0).unwrap();
        assert!(!text.contains("SECRET"));
        assert_eq!(e.0.details["field"], "query");
        let e = opt_value::<u64>(Some("SECRET".into()), "after_seq").unwrap_err();
        assert!(!serde_json::to_string(&e.0).unwrap().contains("SECRET"));
        let e = path_id::<daromadar_types::RunId>("SECRET", "run_id").unwrap_err();
        assert_eq!(e.0.details["field"], "run_id");
    }
}
