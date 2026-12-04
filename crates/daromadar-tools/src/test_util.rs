//! Test doubles for the dispatcher's tests (feature `test-util`; also compiled under `cfg(test)`).
//!
//! [`TestRegistry::build`] makes a [`ToolRegistry`] and its [`PermitMint`] over test tools whose class, Cedar
//! action, binding and behaviour the test chooses ([`TestTool`]). Behaviours: answer ok, fail with a chosen
//! error, end indeterminate, hold until released ([`HoldControl`]; with a selectable class for the SEC-EFF-05
//! variants), panic, and ask the owner a question through [`InteractionService::ask`] (the question producer
//! of spec 12's question tests). Every handler records the call ids it was entered with ([`ToolProbe`]), so a
//! test can assert that a handler was never entered.
//!
//! Every test tool takes one optional string argument, `input` (at most 1 000 characters), and binds to the
//! [`ResourceBinding`] its builder names (default [`ResourceBinding::Owner`]).
//!
//! The service fakes: [`FakeInteraction`] records questions and notifications and answers as configured;
//! [`NoArtifacts`] stores nothing. Spec 00 R8 keeps this module out of shipped builds.

use crate::binding::ResourceBinding;
use crate::catalog::{ActionRule, Annotations, ClassRule, Latency, ToolGroup, ToolSpec};
use crate::config::ToolsConfig;
use crate::ctx::ToolCtx;
use crate::error::{ToolError, ToolErrorKind};
use crate::outcome::{OutNode, ToolOutput};
use crate::parse::{self, ParseEnv, ParseFailure, ParsedCall, TypedArgs};
use crate::permit::PermitMint;
use crate::registry::{ApprovalSummary, ToolHandler, ToolRegistry};
use crate::services::{
    ArtifactError, ArtifactMeta, ArtifactStore, AskOutcome, CharSlice, InteractionError,
    InteractionService, Match, NewArtifact, Notice, Question, ToolServices,
};
use daromadar_types::dispatch::{CancelSignal, TurnBinding, TurnEffect};
use daromadar_types::{
    ActorId, ArtifactId, CallId, IdGen, NotificationId, ProviderId, RunId, SeededEntropy,
    SimulatedClock, TaintSet, ToolClass, TurnId, WorkspaceId,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::watch;

/// The schema of every test tool.
pub const TEST_SCHEMA: &str = r#"{"type":"object","additionalProperties":false,"properties":{"input":{"type":"string","maxLength":1000}}}"#;

/// The start time of [`test_ctx`]'s simulated clock (2026-01-01T00:00:00Z).
pub const TEST_START_MS: i64 = 1_767_225_600_000;

/// The typed arguments of a test tool.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestArgs {
    /// The optional input text.
    #[serde(default)]
    pub input: Option<String>,
}

impl TestArgs {
    /// The schema properties.
    pub const FIELDS: &'static [&'static str] = &["input"];
}

/// What a test tool does when executed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Behaviour {
    /// Returns `{echo: <input or "">}`.
    Ok,
    /// Fails with this kind; the message is fixed.
    Error {
        /// The error kind.
        kind: ToolErrorKind,
        /// Whether the error is retryable.
        retryable: bool,
    },
    /// Fails as indeterminate.
    Indeterminate,
    /// Waits until its [`HoldControl`] is released, then answers like [`Behaviour::Ok`]. Never aborted.
    Hold,
    /// Panics inside `execute`.
    Panic,
    /// Asks the owner `input` (or a fixed question) through [`InteractionService::ask`].
    Ask,
}

/// The fixed message of [`Behaviour::Error`].
pub const ERROR_MESSAGE: &str = "the test tool failed";
/// The cause of [`Behaviour::Indeterminate`].
pub const INDETERMINATE_CAUSE: &str = "the test connection was lost after the action was sent";
/// The question [`Behaviour::Ask`] asks without `input`.
pub const DEFAULT_QUESTION: &str = "Which option do you prefer?";

/// A test tool to put into a [`TestRegistry`].
#[derive(Clone, Debug)]
pub struct TestTool {
    name: &'static str,
    class: ToolClass,
    action: &'static str,
    behaviour: Behaviour,
    binding: ResourceBinding,
    bind_error: Option<ToolError>,
}

impl TestTool {
    /// A tool named `name` (`^[a-z][a-z0-9_]{0,40}$`), class `Read`, action `interact`, behaviour `Ok`, bound to
    /// the owner.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            class: ToolClass::Read,
            action: "interact",
            behaviour: Behaviour::Ok,
            binding: ResourceBinding::Owner,
            bind_error: None,
        }
    }

    /// Sets the class (and the annotations that follow from it).
    #[must_use]
    pub fn class(mut self, class: ToolClass) -> Self {
        self.class = class;
        self
    }

    /// Sets the Cedar action.
    #[must_use]
    pub fn action(mut self, action: &'static str) -> Self {
        self.action = action;
        self
    }

    /// Sets the behaviour.
    #[must_use]
    pub fn behaviour(mut self, behaviour: Behaviour) -> Self {
        self.behaviour = behaviour;
        self
    }

    /// Sets the binding `bind` returns.
    #[must_use]
    pub fn binding(mut self, binding: ResourceBinding) -> Self {
        self.binding = binding;
        self
    }

    /// Makes `bind` fail with `error`.
    #[must_use]
    pub fn bind_error(mut self, error: ToolError) -> Self {
        self.bind_error = Some(error);
        self
    }

    fn spec(&self) -> &'static ToolSpec {
        let class = self.class;
        // Leaked once per built tool: test registries live for the test process.
        Box::leak(Box::new(ToolSpec {
            name: self.name,
            title: "Test tool",
            description: "A test tool of daromadar_tools::test_util.",
            input_schema: TEST_SCHEMA,
            class: ClassRule::Fixed(class),
            action: ActionRule::Fixed(self.action),
            annotations: Annotations {
                read_only: class == ToolClass::Read,
                destructive: class == ToolClass::Effect,
                idempotent: class != ToolClass::Effect,
                open_world: false,
            },
            latency: Latency::Fast,
            group: ToolGroup::Interact,
            spill_fields: &[],
        }))
    }
}

/// Lets a test wait for and release [`Behaviour::Hold`] calls.
#[derive(Clone, Debug)]
pub struct HoldControl {
    started: Arc<watch::Sender<usize>>,
    released: Arc<watch::Sender<bool>>,
}

impl HoldControl {
    fn new() -> Self {
        Self {
            started: Arc::new(watch::channel(0).0),
            released: Arc::new(watch::channel(false).0),
        }
    }

    async fn enter(&self) {
        self.started.send_modify(|n| *n += 1);
        let mut released = self.released.subscribe();
        // Err only when the sender is gone, which `self` prevents.
        let _ = released.wait_for(|r| *r).await;
    }

    /// How many calls have entered the hold.
    pub fn started(&self) -> usize {
        *self.started.borrow()
    }

    /// Waits until at least `n` calls have entered the hold.
    pub async fn wait_started(&self, n: usize) {
        let mut started = self.started.subscribe();
        let _ = started.wait_for(|c| *c >= n).await;
    }

    /// Releases every held call, and every later one.
    pub fn release(&self) {
        self.released.send_replace(true);
    }
}

/// What a test can observe of one test tool.
#[derive(Clone, Debug)]
pub struct ToolProbe {
    calls: Arc<Mutex<Vec<CallId>>>,
    hold: HoldControl,
}

impl ToolProbe {
    /// The call ids the handler was entered with, in order.
    pub fn calls(&self) -> Vec<CallId> {
        lock(&self.calls).clone()
    }

    /// The hold control (used by [`Behaviour::Hold`] tools).
    pub fn hold(&self) -> &HoldControl {
        &self.hold
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A registry of test tools with its permit mint and probes.
#[derive(Debug)]
pub struct TestRegistry {
    /// The registry.
    pub registry: ToolRegistry,
    /// Its one permit mint.
    pub mint: PermitMint,
    probes: BTreeMap<&'static str, ToolProbe>,
}

impl TestRegistry {
    /// Builds a registry over `tools` (listing order = iteration order; a repeated name keeps the first).
    pub fn build(tools: impl IntoIterator<Item = TestTool>) -> TestRegistry {
        let mut probes = BTreeMap::new();
        let mut handlers: Vec<Arc<dyn ToolHandler>> = Vec::new();
        for tool in tools {
            if probes.contains_key(tool.name) {
                continue;
            }
            let probe = ToolProbe {
                calls: Arc::new(Mutex::new(Vec::new())),
                hold: HoldControl::new(),
            };
            probes.insert(tool.name, probe.clone());
            handlers.push(Arc::new(TestHandler {
                spec: tool.spec(),
                tool,
                probe,
            }));
        }
        let (registry, mint) = ToolRegistry::from_handlers(handlers);
        TestRegistry {
            registry,
            mint,
            probes,
        }
    }

    /// The probe of a tool. Panics for a name the registry does not list (a test-setup error).
    pub fn probe(&self, name: &str) -> &ToolProbe {
        match self.probes.get(name) {
            Some(p) => p,
            None => panic!("no test tool named {name}"),
        }
    }
}

struct TestHandler {
    spec: &'static ToolSpec,
    tool: TestTool,
    probe: ToolProbe,
}

fn input_of(call: &ParsedCall) -> String {
    match &call.args {
        TypedArgs::Test(a) => a.input.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

fn echo(call: &ParsedCall) -> ToolOutput {
    ToolOutput::fields(vec![("echo", OutNode::Str(input_of(call)))])
}

#[async_trait::async_trait]
impl ToolHandler for TestHandler {
    fn spec(&self) -> &'static ToolSpec {
        self.spec
    }

    fn parse(
        &self,
        args: &Map<String, Value>,
        _env: &ParseEnv,
    ) -> Result<ParsedCall, ParseFailure> {
        let (typed, normalized) = parse::typed_args::<TestArgs>(self.spec, args, |_| Ok(()))
            .map_err(ParseFailure::Invalid)?;
        parse::resolve_call(self.spec, TypedArgs::Test(typed), normalized, None)
            .map_err(ParseFailure::Invalid)
    }

    async fn bind(&self, _call: &ParsedCall, _ctx: &ToolCtx) -> Result<ResourceBinding, ToolError> {
        match &self.tool.bind_error {
            Some(e) => Err(e.clone()),
            None => Ok(self.tool.binding.clone()),
        }
    }

    fn summary(&self, call: &ParsedCall, _binding: &ResourceBinding) -> ApprovalSummary {
        ApprovalSummary {
            title: format!("Test tool {}", self.spec.name),
            details: vec![("input".to_owned(), input_of(call))],
        }
    }

    async fn execute(
        &self,
        call: &ParsedCall,
        _binding: &ResourceBinding,
        ctx: &ToolCtx,
    ) -> Result<ToolOutput, ToolError> {
        lock(&self.probe.calls).push(ctx.call_id);
        match &self.tool.behaviour {
            Behaviour::Ok => Ok(echo(call)),
            Behaviour::Error { kind, retryable } => Err(ToolError {
                kind: kind.clone(),
                message: ERROR_MESSAGE.to_owned(),
                retryable: *retryable,
            }),
            Behaviour::Indeterminate => Err(ToolError::new(
                ToolErrorKind::Indeterminate {
                    cause: INDETERMINATE_CAUSE,
                },
                INDETERMINATE_CAUSE,
            )),
            Behaviour::Hold => {
                self.probe.hold.enter().await;
                Ok(echo(call))
            }
            Behaviour::Panic => panic!("test_util panic handler of {}", self.spec.name),
            Behaviour::Ask => {
                let input = input_of(call);
                let question = Question {
                    question: if input.is_empty() {
                        DEFAULT_QUESTION.to_owned()
                    } else {
                        input
                    },
                    options: Vec::new(),
                    allow_free_text: true,
                };
                match ctx
                    .services
                    .interaction
                    .ask(&ctx.binding, ctx.call_id, question)
                    .await
                {
                    Ok(AskOutcome::Sent(id)) => Ok(ToolOutput {
                        fields: vec![("question_id", OutNode::Str(id.to_string()))],
                        turn_effect: Some(TurnEffect::AskedUser { question_id: id }),
                        ..ToolOutput::default()
                    }),
                    Ok(AskOutcome::TurnHasQuestion(question_id)) => Err(ToolError::new(
                        ToolErrorKind::TurnHasQuestion { question_id },
                        "this turn already asked a question",
                    )),
                    Err(_) => Err(ToolError::new(
                        ToolErrorKind::Unavailable,
                        "the question could not be stored",
                    )),
                }
            }
        }
    }
}

/// How [`FakeInteraction::ask`] answers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FakeAsk {
    /// Stores the question; its id is the call id's UUID.
    Send,
    /// Answers that the turn already has this question.
    TurnHasQuestion(NotificationId),
    /// Fails with this error.
    Fail(InteractionError),
}

#[derive(Debug)]
struct FakeInteractionState {
    ask: FakeAsk,
    questions: Vec<(CallId, Question)>,
    notices: Vec<(CallId, Notice, NotificationId)>,
}

/// A recording [`InteractionService`].
#[derive(Debug)]
pub struct FakeInteraction {
    state: Mutex<FakeInteractionState>,
}

impl Default for FakeInteraction {
    fn default() -> Self {
        Self {
            state: Mutex::new(FakeInteractionState {
                ask: FakeAsk::Send,
                questions: Vec::new(),
                notices: Vec::new(),
            }),
        }
    }
}

impl FakeInteraction {
    /// Sets how later `ask` calls answer.
    pub fn set_ask(&self, ask: FakeAsk) {
        lock(&self.state).ask = ask;
    }

    /// The stored questions with their call ids.
    pub fn questions(&self) -> Vec<(CallId, Question)> {
        lock(&self.state).questions.clone()
    }

    /// The stored notifications with their call ids.
    pub fn notices(&self) -> Vec<(CallId, Notice)> {
        lock(&self.state)
            .notices
            .iter()
            .map(|(c, n, _)| (*c, n.clone()))
            .collect()
    }
}

#[async_trait::async_trait]
impl InteractionService for FakeInteraction {
    async fn ask(
        &self,
        _b: &TurnBinding,
        call_id: CallId,
        q: Question,
    ) -> Result<AskOutcome, InteractionError> {
        let mut state = lock(&self.state);
        match state.ask {
            FakeAsk::Send => {
                state.questions.push((call_id, q));
                Ok(AskOutcome::Sent(NotificationId::from_uuid(
                    call_id.as_uuid(),
                )))
            }
            FakeAsk::TurnHasQuestion(id) => Ok(AskOutcome::TurnHasQuestion(id)),
            FakeAsk::Fail(e) => Err(e),
        }
    }

    async fn notify(
        &self,
        _b: &TurnBinding,
        call_id: CallId,
        n: Notice,
    ) -> Result<(NotificationId, bool), InteractionError> {
        let mut state = lock(&self.state);
        if let Some((_, _, id)) = state.notices.iter().find(|(_, old, _)| old == &n) {
            return Ok((*id, false));
        }
        let id = NotificationId::from_uuid(call_id.as_uuid());
        state.notices.push((call_id, n, id));
        Ok((id, true))
    }
}

/// An [`ArtifactStore`] that stores nothing: `put` is `Unavailable`, lookups are `NotFound` or `None`.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoArtifacts;

#[async_trait::async_trait]
impl ArtifactStore for NoArtifacts {
    async fn put(&self, _meta: NewArtifact, _bytes: Vec<u8>) -> Result<ArtifactId, ArtifactError> {
        Err(ArtifactError::Unavailable)
    }
    async fn meta(&self, _ws: WorkspaceId, _id: ArtifactId) -> Result<ArtifactMeta, ArtifactError> {
        Err(ArtifactError::NotFound)
    }
    async fn find_by_call(
        &self,
        _ws: WorkspaceId,
        _call_id: CallId,
        _field: &str,
    ) -> Result<Option<ArtifactId>, ArtifactError> {
        Ok(None)
    }
    async fn read_chars(
        &self,
        _ws: WorkspaceId,
        _id: ArtifactId,
        _offset: u64,
        _limit: u32,
    ) -> Result<CharSlice, ArtifactError> {
        Err(ArtifactError::NotFound)
    }
    async fn search(
        &self,
        _ws: WorkspaceId,
        _id: ArtifactId,
        _needle: &str,
        _from: u64,
        _max: u32,
        _ctx_chars: u32,
    ) -> Result<Vec<Match>, ArtifactError> {
        Err(ArtifactError::NotFound)
    }
}

/// [`ToolServices`] over `interaction`, [`NoArtifacts`] and the default config.
pub fn services_with(interaction: Arc<dyn InteractionService>) -> Arc<ToolServices> {
    Arc::new(ToolServices {
        interaction,
        artifacts: Arc::new(NoArtifacts),
        cfg: ToolsConfig::default(),
    })
}

/// [`ToolServices`] over a fresh [`FakeInteraction`]; returns the fake too.
pub fn services() -> (Arc<ToolServices>, Arc<FakeInteraction>) {
    let fake = Arc::new(FakeInteraction::default());
    (services_with(fake.clone()), fake)
}

/// A claude turn binding with ids from `ids` (turn 1, attempt 1).
pub fn test_binding(ids: &dyn IdGen) -> TurnBinding {
    TurnBinding {
        workspace_id: WorkspaceId::generate(ids),
        actor_id: ActorId::generate(ids),
        run_id: RunId::generate(ids),
        turn_id: TurnId::generate(ids),
        turn_no: 1,
        attempt: 1,
        provider: ProviderId::claude(),
    }
}

/// A dispatcher-path context (`exec_after_turn = false`) with a simulated clock at [`TEST_START_MS`], seeded
/// entropy and an empty taint.
pub fn test_ctx(services: Arc<ToolServices>, binding: TurnBinding, call_id: CallId) -> ToolCtx {
    ToolCtx {
        binding,
        call_id,
        services,
        clock: Arc::new(SimulatedClock::new(TEST_START_MS)),
        entropy: Arc::new(SeededEntropy::new(1)),
        run_taint: TaintSet::EMPTY,
        cancel: CancelSignal::new(),
        exec_after_turn: false,
    }
}

/// A parse environment in UTC at [`TEST_START_MS`].
pub fn parse_env() -> ParseEnv {
    ParseEnv {
        workspace_tz: jiff::tz::TimeZone::UTC,
        now_ms: TEST_START_MS,
    }
}
