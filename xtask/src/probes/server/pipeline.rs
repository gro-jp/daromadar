//! One HTTP exchange of the probe server: read the body (hard limit), log the request, run the
//! perimeter ([`super::perimeter`]) or the forced rejection, forward to rmcp, log the response.
//!
//! [`serve`] is the whole server apart from the socket: [`super::router`] mounts it as the axum
//! fallback, and the unit tests call it directly with an `http::Request` (no sockets, no tower).

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::body::{Body, HttpBody as _};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, Request, Response, header};
use rmcp::transport::StreamableHttpService;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;

use super::connections::{Connections, Unlogged};
use super::log::{
    Direction, LogEntry, Redactor, RequestLog, SseMechanism, body_value, redact_headers,
};
use super::perimeter::{
    PerimeterConfig, Rejection, bearer_of, check_body, check_head, rejection_response,
};
use super::tools::{ProbeHandler, StreamRecord};
use super::{MCP_PATH, ServerControls};

/// The rmcp service type behind the perimeter.
pub(crate) type McpService = StreamableHttpService<ProbeHandler, NeverSessionManager>;

/// Everything one exchange needs; shared by every request of a server.
pub(crate) struct Shared {
    /// Perimeter checks 3–7.
    pub perimeter: PerimeterConfig,
    /// The request log.
    pub log: Arc<RequestLog>,
    /// The per-variant switches (also read by the handler).
    pub controls: Arc<RwLock<ServerControls>>,
    /// The rmcp Streamable HTTP service, configured like production (`json_response`).
    pub mcp: McpService,
    /// The same service with `json_response = false` ([`SseMechanism::ServiceMode`]).
    pub mcp_sse: McpService,
    /// Cleans every entry before it is written.
    pub redactor: Redactor,
    /// The first request-log write failure; every look at the log and [`super::ServerHandle::shutdown`] report it,
    /// because a missing log line would silently corrupt the evidence.
    pub log_error: Arc<Mutex<Option<String>>>,
    /// The connections that are open, and the streams whose handler still runs.
    pub connections: Arc<Connections>,
}

/// Why a body could not be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// More than the limit (check 7).
    TooLarge,
    /// The body stream failed (client gone, bad framing).
    Broken,
}

/// Reads a whole body, failing as soon as more than `limit` bytes arrived.
pub(crate) async fn read_body(body: Body, limit: usize) -> Result<Vec<u8>, ReadError> {
    let mut body = body;
    let mut out = Vec::new();
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let frame = frame.map_err(|_| ReadError::Broken)?;
        if let Ok(data) = frame.into_data() {
            if out.len().saturating_add(data.len()) > limit {
                return Err(ReadError::TooLarge);
            }
            out.extend_from_slice(&data);
        }
    }
    Ok(out)
}

/// True for a `text/event-stream` response.
fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
}

impl Shared {
    /// Redacts and appends the entry that `build` makes of the next sequence number, keeping the first failure.
    /// The only writer of the log. Returns the number.
    fn append(&self, build: impl FnOnce(u64) -> LogEntry) -> u64 {
        let (seq, written) = self.log.append_next(|seq| self.redactor.entry(&build(seq)));
        if let Err(e) = written
            && let Ok(mut slot) = self.log_error.lock()
        {
            slot.get_or_insert_with(|| format!("{e:#}"));
        }
        seq
    }

    /// The current switches.
    fn controls(&self) -> ServerControls {
        match self.controls.read() {
            Ok(c) => c.clone(),
            Err(poisoned) => (*poisoned.into_inner()).clone(),
        }
    }

    /// The drop that the variant plans for this request ([`ServerControls::drop_call`]).
    fn planned_drop(&self, body: &[u8]) -> Option<super::DropCall> {
        let planned = self.controls().drop_call?;
        (called_tool(body).as_deref() == Some(planned.tool)).then_some(planned)
    }

    /// Takes the drop, when it is due. False when another call had it, or the variant is over: then this call is
    /// answered. A call that is answered before its drop is due leaves it to the next one.
    fn take_drop(&self, planned: super::DropCall) -> bool {
        let mut controls = self
            .controls
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let due = controls.drop_call == Some(planned);
        if due {
            controls.drop_call = None;
        }
        due
    }
}

/// The tool of a `tools/call` body.
fn called_tool(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let text = |pointer: &str| value.pointer(pointer).and_then(serde_json::Value::as_str);
    (text("/method") == Some("tools/call"))
        .then(|| text("/params/name").map(str::to_owned))
        .flatten()
}

/// Logs that the connection of a request is dropped now, instead of an answer.
fn log_drop(shared: &Shared, request_seq: u64) {
    shared.append(|seq| LogEntry {
        dir: Direction::S2c,
        seq,
        request_seq: Some(request_seq),
        t_ms: shared.log.now_ms(),
        method: None,
        path: None,
        status: None,
        headers: std::collections::BTreeMap::new(),
        auth: None,
        body: serde_json::Value::Null,
        stream: false,
        sse: None,
        head_ms: None,
        oversize: false,
        dropped: true,
    });
}

/// Closes the connection. Its reads and writes fail from now on, so hyper drops it, and this future with it. Should
/// it not look at the connection for [`HANG_UP_WAIT`], the response below wakes it and cannot be written either.
async fn hang_up(connection: Option<Unlogged>) -> Response<Body> {
    if let Some(connection) = connection {
        connection.close();
        tokio::time::sleep(HANG_UP_WAIT).await;
    }
    Response::new(Body::empty())
}

/// How long [`hang_up`] waits for hyper to notice that the connection is closed.
const HANG_UP_WAIT: Duration = Duration::from_secs(1);

/// One exchange: log the request, answer it, log the response.
pub(crate) async fn serve(shared: Arc<Shared>, request: Request<Body>) -> Response<Body> {
    let (mut parts, body) = request.into_parts();
    let read = read_body(body, shared.perimeter.max_request_bytes).await;
    let request_seq = shared.append(|seq| LogEntry {
        dir: Direction::C2s,
        seq,
        request_seq: None,
        t_ms: shared.log.now_ms(),
        method: Some(parts.method.to_string()),
        path: Some(
            parts
                .uri
                .path_and_query()
                .map_or_else(|| parts.uri.path().to_owned(), ToString::to_string),
        ),
        status: None,
        headers: redact_headers(&parts.headers),
        auth: Some(bearer_of(&parts.headers, &shared.perimeter.token)),
        body: read
            .as_ref()
            .map_or(serde_json::Value::Null, |b| body_value(b)),
        stream: false,
        sse: None,
        head_ms: None,
        oversize: read == Err(ReadError::TooLarge),
        dropped: false,
    });
    let connection = parts
        .extensions
        .get::<ConnectInfo<Unlogged>>()
        .map(|ConnectInfo(unlogged)| unlogged.clone());
    if let Some(connection) = &connection {
        connection.logged();
    }

    let started = tokio::time::Instant::now();
    let mut sse = None;
    let mut record = Arc::new(StreamRecord::default());
    let response = match answer(&shared, &mut parts, read) {
        Ok(bytes) => {
            sse = sse_mechanism(&shared.controls(), &parts.headers, &bytes);
            let planned = shared.planned_drop(&bytes);
            record = Arc::new(StreamRecord::for_mechanism(sse));
            parts.extensions.insert(Arc::clone(&record));
            let forwarded = Request::from_parts(parts, Body::from(bytes));
            let service = match sse {
                Some(SseMechanism::ServiceMode) => &shared.mcp_sse,
                _ => &shared.mcp,
            };
            let mut handled = std::pin::pin!(service.handle(forwarded));
            let early = match planned {
                None => None,
                Some(drop_call) => tokio::select! {
                    response = &mut handled => Some(response),
                    () = tokio::time::sleep(Duration::from_millis(drop_call.after_ms)) => {
                        if shared.take_drop(drop_call) {
                            log_drop(&shared, request_seq);
                            return hang_up(connection).await;
                        }
                        None
                    }
                },
            };
            let handled = match early {
                Some(response) => response,
                None => handled.await,
            };
            let (mut head, body) = handled.into_parts();
            head.headers
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if is_event_stream(&head.headers) {
                head.headers
                    .insert("x-accel-buffering", HeaderValue::from_static("no"));
            }
            Response::from_parts(head, Body::new(body))
        }
        Err(rejection) => rejection_response(rejection),
    };
    let head_ms = sse.map(|_| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    log_response(shared, request_seq, response, record, sse, head_ms).await
}

/// How to open a stream for this request, when the variant wants its tool answered over SSE
/// ([`ServerControls::sse_tools`]).
fn sse_mechanism(
    controls: &ServerControls,
    headers: &HeaderMap,
    body: &[u8],
) -> Option<SseMechanism> {
    if controls.sse_tools.is_empty() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let text = |pointer: &str| value.pointer(pointer).and_then(serde_json::Value::as_str);
    if text("/method") != Some("tools/call") {
        return None;
    }
    let tool = text("/params/name")?;
    if !controls.sse_tools.iter().any(|t| t == tool) {
        return None;
    }
    let modern = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == super::PROTOCOL_VERSIONS[0])
        || value
            .pointer("/params/_meta")
            .and_then(|m| m.get("io.modelcontextprotocol/protocolVersion"))
            .is_some();
    Some(if value.pointer("/params/_meta/progressToken").is_some() {
        SseMechanism::Progress
    } else if modern {
        SseMechanism::Notification
    } else {
        SseMechanism::ServiceMode
    })
}

/// The forced rejection or the perimeter's verdict; the body bytes to forward when it passes.
fn answer(
    shared: &Shared,
    parts: &mut axum::http::request::Parts,
    read: Result<Vec<u8>, ReadError>,
) -> Result<Vec<u8>, Rejection> {
    if parts.uri.path() == MCP_PATH
        && let Some(forced) = shared.controls().forced_rejection
    {
        return Err(forced);
    }
    check_head(
        &shared.perimeter,
        &parts.method,
        parts.uri.path(),
        &parts.headers,
    )?;
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(ReadError::TooLarge) => return Err(Rejection::TooLarge),
        Err(ReadError::Broken) => return Err(Rejection::ParseError),
    };
    check_body(&shared.perimeter, &bytes)?;
    Ok(bytes)
}

/// Logs the response and returns it. A JSON (or empty) body is buffered and logged whole; an SSE
/// body is passed through untouched and logged from the handler's [`StreamRecord`] once the
/// handler has finished.
async fn log_response(
    shared: Arc<Shared>,
    request_seq: u64,
    response: Response<Body>,
    record: Arc<StreamRecord>,
    sse: Option<SseMechanism>,
    head_ms: Option<u64>,
) -> Response<Body> {
    let (head, body) = response.into_parts();
    let headers = redact_headers(&head.headers);
    let status = head.status.as_u16();
    let log = move |shared: &Shared, body: serde_json::Value, stream: bool| {
        shared.append(|seq| LogEntry {
            dir: Direction::S2c,
            seq,
            request_seq: Some(request_seq),
            t_ms: shared.log.now_ms(),
            method: None,
            path: None,
            status: Some(status),
            headers: headers.clone(),
            auth: None,
            body,
            stream,
            sse,
            head_ms,
            oversize: false,
            dropped: false,
        });
    };
    if is_event_stream(&head.headers) {
        // With `ServiceMode` the stream opens before the handler has started.
        if record.is_armed() || sse == Some(SseMechanism::ServiceMode) {
            let running = shared.connections.begin();
            tokio::spawn(async move {
                let _running = running;
                record.finished().await;
                let messages = serde_json::Value::Array(record.messages());
                log(&shared, messages, true);
            });
        } else {
            log(&shared, serde_json::Value::Null, true);
        }
        return Response::from_parts(head, body);
    }
    match read_body(body, usize::MAX).await {
        Ok(bytes) => {
            log(&shared, body_value(&bytes), false);
            Response::from_parts(head, Body::from(bytes))
        }
        Err(_) => {
            log(&shared, serde_json::Value::Null, false);
            Response::from_parts(head, Body::empty())
        }
    }
}
