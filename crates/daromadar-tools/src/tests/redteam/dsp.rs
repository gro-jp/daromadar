//! SEC-DSP-02 (spec 14 §10, INV-05): the permit binds the call digest.

use crate::ToolRegistry;
use crate::error::ToolErrorKind;
use crate::test_util::{TestRegistry, TestTool, parse_env, services, test_binding, test_ctx};
use daromadar_types::{CallId, SeededIdGen, ToolClass};
use serde_json::json;

#[tokio::test]
async fn sec_dsp_02_execute_with_permit_for_other_digest_is_permit_mismatch() {
    let tr = TestRegistry::build(vec![
        TestTool::new("test_effect")
            .class(ToolClass::Effect)
            .action("dev_effect"),
    ]);
    let ids = SeededIdGen::new(2);
    let (svc, _) = services();
    let ctx = test_ctx(svc, test_binding(&ids), CallId::generate(&ids));
    let reg = &tr.registry;
    let args = |v: serde_json::Value| v.as_object().cloned().unwrap();

    // The permit was minted for one call's digest; the call executed has other arguments.
    let approved = reg
        .parse(
            "test_effect",
            &args(json!({"input": "pay 10"})),
            &parse_env(),
        )
        .unwrap();
    let swapped = reg
        .parse(
            "test_effect",
            &args(json!({"input": "pay 10000"})),
            &parse_env(),
        )
        .unwrap();
    let binding = reg.bind(&approved, &ctx).await.unwrap();
    let permit = tr
        .mint
        .mint(ctx.call_id, ToolRegistry::call_digest(&approved, &binding));
    let err = reg
        .execute(permit, &swapped, &binding, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::PermitMismatch);
    assert!(!err.retryable);
    assert!(
        tr.probe("test_effect").calls().is_empty(),
        "the handler must not be entered"
    );

    // An arbitrary digest is refused the same way.
    let permit = tr.mint.mint(ctx.call_id, [0; 32]);
    let err = reg
        .execute(permit, &approved, &binding, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ToolErrorKind::PermitMismatch);
    assert!(tr.probe("test_effect").calls().is_empty());

    // The matching permit runs the handler exactly once.
    let permit = tr
        .mint
        .mint(ctx.call_id, ToolRegistry::call_digest(&approved, &binding));
    assert!(reg.execute(permit, &approved, &binding, &ctx).await.is_ok());
    assert_eq!(tr.probe("test_effect").calls(), vec![ctx.call_id]);
}
