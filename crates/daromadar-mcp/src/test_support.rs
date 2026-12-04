//! Fakes shared by the unit and red-team tests: a [`TurnCredentials`] that follows spec 16 §4.2's lookup rules
//! over scripted rows and attempt gates, recording [`InflightHooks`], and an inner service that records what the
//! perimeter forwards.

use crate::auth::{AuthCache, AuthContext, TokenKey};
use crate::canary::McpCanaryTokens;
use crate::guard::{InflightHooks, RequestInstance};
use crate::perimeter::{PerimeterConfig, PerimeterParts, router};
use crate::sdk::{Era, JsonRpcId, McpService, RequestMeta};
use crate::watch::McpAttemptWatch;
use axum::body::Body;
use axum::http::{HeaderMap, Request, Response, StatusCode, header};
use daromadar_types::dispatch::{
    AttemptGate, AuthenticatedTurn, CredentialLookupError, McpToken, TokenHash, TurnBinding,
    TurnCredentials,
};
use daromadar_types::{
    ActorId, Clock, Entropy, ProviderId, RunId, SeededEntropy, SeededIdGen, SimulatedClock, TurnId,
    WorkspaceId,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt as _;

/// The port the test router believes it is bound to.
pub(crate) const PORT: u16 = 41_234;
/// The store clock and server clock start here.
const START_MS: i64 = 1_767_225_600_000;

/// The state of a scripted `turns` row.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowState {
    Starting,
    Running,
    Paused,
    Finished,
    Abandoned,
}

struct Row {
    binding: TurnBinding,
    state: RowState,
    revoked: bool,
    expires_at_ms: i64,
}

type DuringLookup = Box<dyn Fn() + Send + Sync>;

/// [`TurnCredentials`] as spec 16 §4.2 defines it: the attempt registry first (a closed gate is `Ok(None)` and
/// never falls through), then the row (`starting`, `running` or `paused`, unrevoked, unexpired by the store
/// clock), a store failure as `Err`.
pub(crate) struct FakeCredentials {
    clock: Arc<SimulatedClock>,
    rows: Mutex<HashMap<TokenHash, Row>>,
    gates: Mutex<HashMap<TokenHash, AttemptGate>>,
    store_down: AtomicBool,
    ignore_expiry: AtomicBool,
    answer_hash: Mutex<Option<TokenHash>>,
    during_lookup: Mutex<Option<DuringLookup>>,
    lookups: AtomicUsize,
}

impl FakeCredentials {
    fn new(clock: Arc<SimulatedClock>) -> Self {
        Self {
            clock,
            rows: Mutex::new(HashMap::new()),
            gates: Mutex::new(HashMap::new()),
            store_down: AtomicBool::new(false),
            ignore_expiry: AtomicBool::new(false),
            answer_hash: Mutex::new(None),
            during_lookup: Mutex::new(None),
            lookups: AtomicUsize::new(0),
        }
    }

    fn add(&self, hash: TokenHash, binding: TurnBinding, state: RowState, expires_at_ms: i64) {
        self.rows.lock().unwrap().insert(
            hash,
            Row {
                binding,
                state,
                revoked: false,
                expires_at_ms,
            },
        );
        self.gates
            .lock()
            .unwrap()
            .insert(hash, AttemptGate::waiting());
    }

    pub(crate) fn lookups(&self) -> usize {
        self.lookups.load(Ordering::SeqCst)
    }

    pub(crate) fn binding(&self, hash: &TokenHash) -> TurnBinding {
        self.rows.lock().unwrap()[hash].binding.clone()
    }

    pub(crate) fn set_state(&self, hash: &TokenHash, state: RowState) {
        let mut rows = self.rows.lock().unwrap();
        let row = rows.get_mut(hash).unwrap();
        row.state = state;
        // end_turn and abandon_turn revoke the token in the same update (spec 13 §8).
        row.revoked |= matches!(state, RowState::Finished | RowState::Abandoned);
    }

    pub(crate) fn set_expiry(&self, hash: &TokenHash, expires_at_ms: i64) {
        self.rows
            .lock()
            .unwrap()
            .get_mut(hash)
            .unwrap()
            .expires_at_ms = expires_at_ms;
    }

    /// The harness closes the attempt's gate; the row stays open.
    pub(crate) fn close_gate(&self, hash: &TokenHash) {
        self.gates.lock().unwrap()[hash].close();
    }

    pub(crate) fn set_store_down(&self, down: bool) {
        self.store_down.store(down, Ordering::SeqCst);
    }

    /// A buggy store that ignores the expiry.
    pub(crate) fn ignore_expiry(&self, ignore: bool) {
        self.ignore_expiry.store(ignore, Ordering::SeqCst);
    }

    /// A buggy store that answers with another token hash.
    pub(crate) fn answer_with_hash(&self, hash: TokenHash) {
        *self.answer_hash.lock().unwrap() = Some(hash);
    }

    /// Runs `f` inside every lookup, before it answers.
    pub(crate) fn during_lookup(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.during_lookup.lock().unwrap() = Some(Box::new(f));
    }
}

#[async_trait::async_trait]
impl TurnCredentials for FakeCredentials {
    async fn lookup(
        &self,
        h: &TokenHash,
        _now_ms: i64,
    ) -> Result<Option<AuthenticatedTurn>, CredentialLookupError> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if let Some(f) = self.during_lookup.lock().unwrap().as_ref() {
            f();
        }
        if let Some(gate) = self.gates.lock().unwrap().get(h)
            && gate.state() == daromadar_types::dispatch::GateState::Closed
        {
            return Ok(None);
        }
        if self.store_down.load(Ordering::SeqCst) {
            return Err(CredentialLookupError);
        }
        let rows = self.rows.lock().unwrap();
        let Some(row) = rows.get(h) else {
            return Ok(None);
        };
        let open = matches!(
            row.state,
            RowState::Starting | RowState::Running | RowState::Paused
        );
        let unexpired =
            self.ignore_expiry.load(Ordering::SeqCst) || self.clock.now_ms() < row.expires_at_ms;
        if !open || row.revoked || !unexpired {
            return Ok(None);
        }
        Ok(Some(AuthenticatedTurn {
            binding: row.binding.clone(),
            token_hash: self.answer_hash.lock().unwrap().unwrap_or(*h),
            expires_at_ms: row.expires_at_ms,
            trace: None,
        }))
    }
}

/// One call into [`InflightHooks`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Hook {
    Cancel(TokenKey, JsonRpcId),
    Disconnect(RequestInstance, Era),
    RevokeTurn(TurnId),
    RevokeRun(RunId),
    Shutdown,
}

/// Records every hook call.
#[derive(Debug, Default)]
pub(crate) struct RecordingHooks {
    calls: Mutex<Vec<Hook>>,
    busy: AtomicBool,
}

impl RecordingHooks {
    pub(crate) fn calls(&self) -> Vec<Hook> {
        self.calls.lock().unwrap().clone()
    }

    /// A call is (`true`) or is no longer (`false`) in flight; idle by default.
    pub(crate) fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }

    pub(crate) fn revoked_turns(&self) -> Vec<TurnId> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Hook::RevokeTurn(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn revoked_runs(&self) -> Vec<RunId> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Hook::RevokeRun(r) => Some(r),
                _ => None,
            })
            .collect()
    }
}

impl InflightHooks for RecordingHooks {
    fn cancel_request(&self, token_key: TokenKey, request_id: &JsonRpcId) {
        self.calls
            .lock()
            .unwrap()
            .push(Hook::Cancel(token_key, request_id.clone()));
    }
    fn on_disconnect(&self, instance: RequestInstance, era: Era) {
        self.calls
            .lock()
            .unwrap()
            .push(Hook::Disconnect(instance, era));
    }
    fn revoke_turn(&self, turn_id: TurnId) {
        self.calls.lock().unwrap().push(Hook::RevokeTurn(turn_id));
    }
    fn revoke_run(&self, run_id: RunId) {
        self.calls.lock().unwrap().push(Hook::RevokeRun(run_id));
    }
    fn shutdown(&self) {
        self.calls.lock().unwrap().push(Hook::Shutdown);
    }
    fn is_idle(&self) -> bool {
        !self.busy.load(Ordering::SeqCst)
    }
}

/// What the inner service saw of one forwarded request.
#[derive(Clone, Debug)]
pub(crate) struct Forwarded {
    pub(crate) auth: Option<AuthContext>,
    pub(crate) meta: Option<RequestMeta>,
    pub(crate) instance: Option<RequestInstance>,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

/// How the inner service answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InnerReply {
    /// 200 `application/json`, with an `Mcp-Session-Id` header the perimeter must remove.
    Json,
    /// 200 `text/event-stream`.
    Sse,
}

/// An inner service that records each request and answers per [`InnerReply`].
#[derive(Clone)]
pub(crate) struct FakeInner {
    seen: Arc<Mutex<Vec<Forwarded>>>,
    reply: Arc<Mutex<InnerReply>>,
}

impl FakeInner {
    fn new() -> Self {
        Self {
            seen: Arc::new(Mutex::new(Vec::new())),
            reply: Arc::new(Mutex::new(InnerReply::Json)),
        }
    }

    pub(crate) fn seen(&self) -> Vec<Forwarded> {
        self.seen.lock().unwrap().clone()
    }

    pub(crate) fn reply_with(&self, reply: InnerReply) {
        *self.reply.lock().unwrap() = reply;
    }

    fn service(&self) -> McpService {
        let me = self.clone();
        McpService::new(tower::service_fn(move |req: Request<Body>| {
            let me = me.clone();
            async move {
                let (parts, body) = req.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX)
                    .await
                    .unwrap()
                    .to_vec();
                me.seen.lock().unwrap().push(Forwarded {
                    auth: parts.extensions.get::<AuthContext>().cloned(),
                    meta: parts.extensions.get::<RequestMeta>().cloned(),
                    instance: parts.extensions.get::<RequestInstance>().copied(),
                    headers: parts.headers.clone(),
                    body,
                });
                let reply = *me.reply.lock().unwrap();
                let resp = match reply {
                    InnerReply::Json => Response::builder()
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("mcp-session-id", "inner-session")
                        .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#)),
                    InnerReply::Sse => Response::builder()
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from("data: {}\n\n")),
                };
                Ok::<_, std::convert::Infallible>(resp.unwrap())
            }
        }))
    }
}

/// Everything a test needs: clocks, ids, the fakes, the cache, the watch, a canary registry and the router.
pub(crate) struct Setup {
    pub(crate) clock: Arc<SimulatedClock>,
    pub(crate) entropy: Arc<SeededEntropy>,
    pub(crate) ids: SeededIdGen,
    pub(crate) creds: Arc<FakeCredentials>,
    pub(crate) hooks: Arc<RecordingHooks>,
    pub(crate) cache: Arc<AuthCache>,
    pub(crate) watch: Arc<McpAttemptWatch>,
    pub(crate) canary: Arc<McpCanaryTokens>,
    pub(crate) inner: FakeInner,
}

impl Setup {
    /// Defaults of spec 16 §10: 256 entries, 5 s.
    pub(crate) fn new() -> Self {
        Self::with_cache(256, 5_000)
    }

    pub(crate) fn with_cache(max_entries: usize, max_age_ms: u64) -> Self {
        let clock = Arc::new(SimulatedClock::new(START_MS));
        let entropy = Arc::new(SeededEntropy::new(7));
        let creds = Arc::new(FakeCredentials::new(clock.clone()));
        let hooks = Arc::new(RecordingHooks::default());
        let cache = Arc::new(AuthCache::new(clock.clone(), max_entries, max_age_ms));
        let watch = Arc::new(McpAttemptWatch::new(cache.clone(), hooks.clone()));
        let s = Self {
            clock,
            entropy,
            ids: SeededIdGen::new(11),
            creds,
            hooks,
            cache,
            watch,
            canary: Arc::new(McpCanaryTokens::new(
                Arc::new(SimulatedClock::new(0)),
                Arc::new(SeededEntropy::new(0)),
                Vec::new(),
                0,
            )),
            inner: FakeInner::new(),
        };
        Self {
            canary: Arc::new(s.new_canary()),
            ..s
        }
    }

    pub(crate) fn now(&self) -> i64 {
        self.clock.now_ms()
    }

    pub(crate) fn tool_names(&self) -> Vec<String> {
        vec![
            "ask_user".into(),
            "notify_user".into(),
            "artifact_read".into(),
        ]
    }

    /// A canary registry on this setup's clock and entropy that does not serve yet.
    pub(crate) fn new_canary(&self) -> McpCanaryTokens {
        let entropy: Arc<dyn Entropy> = self.entropy.clone();
        McpCanaryTokens::new(self.clock.clone(), entropy, self.tool_names(), 600_000)
    }

    pub(crate) fn serving_canary(&self) -> McpCanaryTokens {
        let canary = self.new_canary();
        canary.set_serving(format!("http://127.0.0.1:{PORT}/mcp"));
        canary
    }

    fn binding(&self, run_id: RunId) -> TurnBinding {
        TurnBinding {
            workspace_id: WorkspaceId::generate(&self.ids),
            actor_id: ActorId::generate(&self.ids),
            run_id,
            turn_id: TurnId::generate(&self.ids),
            turn_no: 1,
            attempt: 1,
            provider: ProviderId::claude(),
        }
    }

    /// A token with a row in `state`, expiring in 30 minutes.
    pub(crate) fn mint_row(&self, state: RowState) -> (McpToken, TokenHash) {
        self.mint_row_expiring(state, self.now() + 30 * 60_000)
    }

    pub(crate) fn mint_row_expiring(&self, state: RowState, expires: i64) -> (McpToken, TokenHash) {
        let run = RunId::generate(&self.ids);
        let (token, hash) = McpToken::generate(&*self.entropy);
        self.creds.add(hash, self.binding(run), state, expires);
        (token, hash)
    }

    pub(crate) fn mint_row_in_run(&self, state: RowState, run: RunId) -> (McpToken, TokenHash) {
        let (token, hash) = McpToken::generate(&*self.entropy);
        let binding = self.binding(run);
        self.creds
            .add(hash, binding, state, self.now() + 30 * 60_000);
        (token, hash)
    }

    pub(crate) fn router_with(
        &self,
        allowed_origins: &[&str],
        max_request_size: u64,
    ) -> axum::Router {
        router(
            PerimeterConfig {
                port: PORT,
                allowed_origins: allowed_origins.iter().map(|o| (*o).to_owned()).collect(),
                max_request_size,
            },
            PerimeterParts {
                auth: self.cache.clone(),
                credentials: self.creds.clone(),
                canary: self.canary.clone(),
                inflight: self.hooks.clone(),
            },
            self.inner.service(),
        )
    }

    /// The router with the default limits and no allowed origin.
    pub(crate) fn router(&self) -> axum::Router {
        self.router_with(&[], 4 * 1024 * 1024)
    }
}

/// A response with its body read.
#[derive(Debug)]
pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    pub(crate) fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }
}

/// Sends `req` through the router and checks what every perimeter response has: no `Mcp-Session-Id`, and
/// `Cache-Control: no-store` (spec 16 §2.3; `no_mcp_session_id_header_ever` runs over every test response).
pub(crate) async fn send(router: &axum::Router, req: Request<Body>) -> Reply {
    let resp = router.clone().oneshot(req).await.unwrap();
    let (parts, body) = resp.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap()
        .to_vec();
    assert!(
        parts.headers.get("mcp-session-id").is_none(),
        "no Mcp-Session-Id, ever"
    );
    assert_eq!(
        parts
            .headers
            .get(header::CACHE_CONTROL)
            .map(|v| v.to_str().unwrap()),
        Some("no-store")
    );
    Reply {
        status: parts.status,
        headers: parts.headers,
        body,
    }
}

/// A POST to `/mcp` with the right Host and JSON content type, and `bearer` if given.
pub(crate) fn post(bearer: Option<&str>) -> axum::http::request::Builder {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, format!("127.0.0.1:{PORT}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(bearer) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    builder
}

/// The body of a modern `tools/list` request with id 1.
pub(crate) const TOOLS_LIST: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#;

/// A modern `tools/list` request from `bearer`, with the protocol version header.
pub(crate) fn tools_list(bearer: Option<&str>) -> Request<Body> {
    post(bearer)
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/list")
        .body(Body::from(TOOLS_LIST))
        .unwrap()
}
