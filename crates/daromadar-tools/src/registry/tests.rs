//! Registry tests: parse, bind, digest and execute through a permit with the `test_util` handlers (spec 16
//! §7.2; the Done line of this package), and the test doubles themselves.

use super::*;
use crate::outcome::OutNode;
use crate::parse::TypedArgs;
use crate::services::{ArtifactError, ArtifactStore, InteractionError, Notice, NoticeLevel};
use crate::test_util::{
    Behaviour, DEFAULT_QUESTION, ERROR_MESSAGE, FakeAsk, INDETERMINATE_CAUSE, NoArtifacts,
    TestArgs, TestRegistry, TestTool, parse_env, services, test_binding, test_ctx,
};
use daromadar_types::dispatch::TurnEffect;
use daromadar_types::{
    ArtifactId, CallId, IdGen, NotificationId, SeededIdGen, ToolClass, WorkspaceId,
};
use serde_json::json;

fn args(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

struct Setup {
    tr: TestRegistry,
    ids: SeededIdGen,
}

fn setup(tools: Vec<TestTool>) -> Setup {
    Setup {
        tr: TestRegistry::build(tools),
        ids: SeededIdGen::new(21),
    }
}

impl Setup {
    fn ctx(&self) -> (ToolCtx, Arc<crate::test_util::FakeInteraction>) {
        let (services, fake) = services();
        let ctx = test_ctx(
            services,
            test_binding(&self.ids),
            CallId::generate(&self.ids),
        );
        (ctx, fake)
    }

    /// Parse, bind, digest, mint and execute, as the dispatcher does.
    async fn run(&self, tool: &str, input: Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let reg = &self.tr.registry;
        let call = reg.parse(tool, &args(input), &parse_env()).unwrap();
        let binding = reg.bind(&call, ctx).await?;
        let digest = ToolRegistry::call_digest(&call, &binding);
        let permit = self.tr.mint.mint(ctx.call_id, digest);
        reg.execute(permit, &call, &binding, ctx).await
    }
}

#[tokio::test]
async fn dispatcher_can_parse_bind_digest_and_execute_through_a_permit() {
    let s = setup(vec![
        TestTool::new("test_ok")
            .class(ToolClass::Effect)
            .action("dev_effect"),
    ]);
    let (ctx, _) = s.ctx();
    let reg = &s.tr.registry;
    let call = reg
        .parse("test_ok", &args(json!({"input": "hi"})), &parse_env())
        .unwrap();
    assert_eq!((call.class, call.action), (ToolClass::Effect, "dev_effect"));
    assert_eq!(call.normalized, json!({"input": "hi"}));
    assert_eq!(
        call.args,
        TypedArgs::Test(TestArgs {
            input: Some("hi".into())
        })
    );
    let binding = reg.bind(&call, &ctx).await.unwrap();
    assert_eq!(binding, ResourceBinding::Owner);
    let digest = ToolRegistry::call_digest(&call, &binding);
    assert_eq!(digest, crate::digest::call_digest(&call, &binding));
    let permit = s.tr.mint.mint(ctx.call_id, digest);
    let out = reg.execute(permit, &call, &binding, &ctx).await.unwrap();
    assert_eq!(out.fields, vec![("echo", OutNode::Str("hi".into()))]);
    assert_eq!(s.tr.probe("test_ok").calls(), vec![ctx.call_id]);
}

#[tokio::test]
async fn execute_with_permit_for_other_call_id_is_permit_mismatch() {
    let s = setup(vec![TestTool::new("test_ok")]);
    let (ctx, _) = s.ctx();
    let reg = &s.tr.registry;
    let call = reg.parse("test_ok", &Map::new(), &parse_env()).unwrap();
    let binding = reg.bind(&call, &ctx).await.unwrap();
    let digest = ToolRegistry::call_digest(&call, &binding);
    let permit = s.tr.mint.mint(CallId::generate(&s.ids), digest);
    let err = reg
        .execute(permit, &call, &binding, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::PermitMismatch);
    assert!(s.tr.probe("test_ok").calls().is_empty());
}

#[tokio::test]
async fn permit_for_another_binding_is_permit_mismatch() {
    let s = setup(vec![TestTool::new("test_ok")]);
    let (ctx, _) = s.ctx();
    let reg = &s.tr.registry;
    let call = reg.parse("test_ok", &Map::new(), &parse_env()).unwrap();
    let other = ResourceBinding::MemoryItem { id: "x".into() };
    let permit =
        s.tr.mint
            .mint(ctx.call_id, ToolRegistry::call_digest(&call, &other));
    let err = reg
        .execute(permit, &call, &ResourceBinding::Owner, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::PermitMismatch);
    assert!(s.tr.probe("test_ok").calls().is_empty());
}

#[tokio::test]
async fn parse_failures() {
    let s = setup(vec![TestTool::new("test_ok")]);
    let reg = &s.tr.registry;
    assert_eq!(
        reg.parse("nope", &Map::new(), &parse_env()).unwrap_err(),
        ParseFailure::UnknownTool
    );
    let ParseFailure::Invalid(p) = reg
        .parse("test_ok", &args(json!({"input": 3, "x": 1})), &parse_env())
        .unwrap_err()
    else {
        panic!("expected invalid");
    };
    let pointers: Vec<_> = p.problems.iter().map(|p| p.pointer.as_str()).collect();
    assert_eq!(pointers, ["/input", "/x"]);
    assert_eq!(
        reg.reparse("test_ok", &json!([1]), &parse_env())
            .unwrap_err(),
        ParseFailure::Invalid(ArgProblems::one("", "must be an object"))
    );
}

#[tokio::test]
async fn reparse_gives_the_same_call_and_digest() {
    let s = setup(vec![TestTool::new("test_ok")]);
    let (ctx, _) = s.ctx();
    let reg = &s.tr.registry;
    let call = reg
        .parse("test_ok", &args(json!({"input": "x"})), &parse_env())
        .unwrap();
    let again = reg
        .reparse("test_ok", &call.normalized, &parse_env())
        .unwrap();
    assert_eq!(again, call);
    let binding = reg.bind(&again, &ctx).await.unwrap();
    assert_eq!(
        ToolRegistry::call_digest(&again, &binding),
        ToolRegistry::call_digest(&call, &binding)
    );
}

#[tokio::test]
async fn bind_error_and_custom_binding() {
    let s = setup(vec![
        TestTool::new("test_bind_fails")
            .bind_error(ToolError::new(ToolErrorKind::NotFound, "stale ref")),
        TestTool::new("test_bound").binding(ResourceBinding::MemoryItem { id: "m1".into() }),
    ]);
    let (ctx, _) = s.ctx();
    let reg = &s.tr.registry;
    let call = reg
        .parse("test_bind_fails", &Map::new(), &parse_env())
        .unwrap();
    assert_eq!(
        reg.bind(&call, &ctx).await.unwrap_err().message,
        "stale ref"
    );
    let call = reg.parse("test_bound", &Map::new(), &parse_env()).unwrap();
    assert_eq!(
        reg.bind(&call, &ctx).await.unwrap(),
        ResourceBinding::MemoryItem { id: "m1".into() }
    );
}

#[tokio::test]
async fn foreign_calls_are_not_executed() {
    let s = setup(vec![TestTool::new("test_ok")]);
    let other = TestRegistry::build(vec![TestTool::new("test_ok")]);
    let (ctx, _) = s.ctx();
    // A call parsed by another registry names a spec this registry does not list, even with the same name.
    let call = other
        .registry
        .parse("test_ok", &Map::new(), &parse_env())
        .unwrap();
    let binding = ResourceBinding::Owner;
    let permit =
        s.tr.mint
            .mint(ctx.call_id, ToolRegistry::call_digest(&call, &binding));
    let err =
        s.tr.registry
            .execute(permit, &call, &binding, &ctx)
            .await
            .unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::NotFound);
    assert_eq!(
        s.tr.registry.bind(&call, &ctx).await.unwrap_err().kind,
        ToolErrorKind::NotFound
    );
    assert_eq!(
        s.tr.registry.summary(&call, &binding),
        ApprovalSummary {
            title: "Test tool".into(),
            details: vec![]
        }
    );
    assert!(s.tr.probe("test_ok").calls().is_empty());
    assert!(other.probe("test_ok").calls().is_empty());
}

#[test]
fn listing_and_digest_of_a_registry() {
    let s = setup(vec![
        TestTool::new("test_b"),
        TestTool::new("test_a").class(ToolClass::IdempotentWrite),
        TestTool::new("test_b").class(ToolClass::Effect),
    ]);
    let reg = &s.tr.registry;
    assert_eq!(reg.expected_tools(), ["test_b", "test_a"]);
    let descriptors = reg.descriptors();
    assert_eq!(descriptors.len(), 2);
    // The first test_b (Read) was kept; the repeated name was dropped.
    assert!(descriptors[0].annotations.read_only);
    assert!(!descriptors[1].annotations.read_only && descriptors[1].annotations.idempotent);
    assert_eq!(reg.catalog_digest(), catalog::catalog_digest(&descriptors));
    assert_eq!(
        reg.spec("test_a").unwrap().class,
        catalog::ClassRule::Fixed(ToolClass::IdempotentWrite)
    );
    assert!(reg.spec("nope").is_none());
    let debug = format!("{reg:?}");
    assert!(debug.contains("test_a") && debug.contains("catalog_digest"));
    assert_eq!(format!("{:?}", s.tr.mint), "PermitMint");
    assert!(format!("{:?}", s.tr).contains("TestRegistry"));
}

#[tokio::test]
async fn summary_comes_from_the_handler() {
    let s = setup(vec![TestTool::new("test_ok")]);
    let reg = &s.tr.registry;
    let call = reg
        .parse("test_ok", &args(json!({"input": "abc"})), &parse_env())
        .unwrap();
    let summary = reg.summary(&call, &ResourceBinding::Owner);
    assert_eq!(summary.title, "Test tool test_ok");
    assert_eq!(
        summary.details,
        vec![("input".to_owned(), "abc".to_owned())]
    );
}

#[tokio::test]
async fn error_and_indeterminate_behaviours() {
    let s = setup(vec![
        TestTool::new("test_error").behaviour(Behaviour::Error {
            kind: ToolErrorKind::Upstream,
            retryable: true,
        }),
        TestTool::new("test_unknown")
            .class(ToolClass::Effect)
            .behaviour(Behaviour::Indeterminate),
    ]);
    let (ctx, _) = s.ctx();
    let err = s.run("test_error", json!({}), &ctx).await.unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str(), err.retryable),
        (ToolErrorKind::Upstream, ERROR_MESSAGE, true)
    );
    let err = s.run("test_unknown", json!({}), &ctx).await.unwrap_err();
    assert_eq!(
        err.kind,
        ToolErrorKind::Indeterminate {
            cause: INDETERMINATE_CAUSE
        }
    );
    assert_eq!(s.tr.probe("test_error").calls(), vec![ctx.call_id]);
    assert_eq!(s.tr.probe("test_unknown").calls(), vec![ctx.call_id]);
}

#[tokio::test]
async fn hold_waits_for_release_with_each_class() {
    for class in [
        ToolClass::Read,
        ToolClass::IdempotentWrite,
        ToolClass::Effect,
    ] {
        let s = Arc::new(setup(vec![
            TestTool::new("test_hold")
                .class(class)
                .behaviour(Behaviour::Hold),
        ]));
        let (ctx, _) = s.ctx();
        assert_eq!(
            s.tr.registry.spec("test_hold").unwrap().class,
            catalog::ClassRule::Fixed(class)
        );
        let hold = s.tr.probe("test_hold").hold().clone();
        assert_eq!(hold.started(), 0);
        let runner = {
            let s = s.clone();
            let ctx = ctx.clone();
            tokio::spawn(async move { s.run("test_hold", json!({"input": "held"}), &ctx).await })
        };
        hold.wait_started(1).await;
        assert_eq!(hold.started(), 1);
        assert!(!runner.is_finished());
        hold.release();
        let out = runner.await.unwrap().unwrap();
        assert_eq!(out.fields, vec![("echo", OutNode::Str("held".into()))]);
        // Released for good: a later call passes straight through.
        assert!(s.run("test_hold", json!({}), &ctx).await.is_ok());
        assert_eq!(hold.started(), 2);
    }
}

#[tokio::test]
async fn panic_behaviour_panics_inside_execute() {
    let s = Arc::new(setup(vec![
        TestTool::new("test_panic").behaviour(Behaviour::Panic),
    ]));
    let (ctx, _) = s.ctx();
    let call_id = ctx.call_id;
    let runner = {
        let s = s.clone();
        tokio::spawn(async move { s.run("test_panic", json!({}), &ctx).await })
    };
    assert!(runner.await.unwrap_err().is_panic());
    assert_eq!(s.tr.probe("test_panic").calls(), vec![call_id]);
}

#[tokio::test]
async fn ask_behaviour_goes_through_the_interaction_service() {
    let s = setup(vec![TestTool::new("test_ask").behaviour(Behaviour::Ask)]);
    let (ctx, fake) = s.ctx();
    let out = s.run("test_ask", json!({}), &ctx).await.unwrap();
    let question_id = NotificationId::from_uuid(ctx.call_id.as_uuid());
    assert_eq!(out.turn_effect, Some(TurnEffect::AskedUser { question_id }));
    assert_eq!(
        out.fields,
        vec![("question_id", OutNode::Str(question_id.to_string()))]
    );
    let questions = fake.questions();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].0, ctx.call_id);
    assert_eq!(questions[0].1.question, DEFAULT_QUESTION);
    assert!(questions[0].1.allow_free_text && questions[0].1.options.is_empty());

    let asked = s
        .run("test_ask", json!({"input": "Ship it?"}), &ctx)
        .await
        .unwrap();
    assert!(asked.turn_effect.is_some());
    assert_eq!(fake.questions()[1].1.question, "Ship it?");

    let earlier = NotificationId::generate(&s.ids);
    fake.set_ask(FakeAsk::TurnHasQuestion(earlier));
    let err = s.run("test_ask", json!({}), &ctx).await.unwrap_err();
    assert_eq!(
        err.kind,
        ToolErrorKind::TurnHasQuestion {
            question_id: earlier
        }
    );
    fake.set_ask(FakeAsk::Fail(InteractionError::Unavailable));
    let err = s.run("test_ask", json!({}), &ctx).await.unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::Unavailable);
    assert_eq!(fake.questions().len(), 2);
}

#[tokio::test]
async fn fake_services() {
    let ids = SeededIdGen::new(3);
    let binding = test_binding(&ids);
    let (services, fake) = services();
    let call = CallId::generate(&ids);
    let notice = Notice {
        message: "m".into(),
        title: None,
        level: NoticeLevel::Warning,
    };
    let (id, created) = services
        .interaction
        .notify(&binding, call, notice.clone())
        .await
        .unwrap();
    assert!(created);
    let (again, created) = services
        .interaction
        .notify(&binding, CallId::generate(&ids), notice.clone())
        .await
        .unwrap();
    assert_eq!((again, created), (id, false));
    assert_eq!(fake.notices(), vec![(call, notice)]);
    assert!(format!("{services:?}").contains("ToolServices"));

    let store = NoArtifacts;
    let ws = WorkspaceId::generate(&ids);
    let art = ArtifactId::generate(&ids as &dyn IdGen);
    assert_eq!(
        store.meta(ws, art).await.unwrap_err(),
        ArtifactError::NotFound
    );
    assert_eq!(store.find_by_call(ws, call, "body").await.unwrap(), None);
    assert_eq!(
        store.read_chars(ws, art, 0, 10).await.unwrap_err(),
        ArtifactError::NotFound
    );
    assert_eq!(
        store.search(ws, art, "x", 0, 1, 1).await.unwrap_err(),
        ArtifactError::NotFound
    );
    let meta = crate::services::NewArtifact {
        workspace_id: ws,
        run_id: binding.run_id,
        call_id: Some(call),
        field: Some("body".into()),
        media_type: "text/plain".into(),
        trust: crate::services::Trust::Untrusted,
        taint: daromadar_types::TaintSet::HTTP,
    };
    assert_eq!(
        store.put(meta, b"x".to_vec()).await.unwrap_err(),
        ArtifactError::Unavailable
    );
    let ctx = test_ctx(services, binding, call);
    assert!(format!("{ctx:?}").contains("exec_after_turn: false"));
    assert_eq!(ctx.clock.now_ms(), crate::test_util::TEST_START_MS);
}
