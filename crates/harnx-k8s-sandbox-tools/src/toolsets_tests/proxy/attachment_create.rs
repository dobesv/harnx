//! The gateway neither offers nor forwards `create_attachment`: a pod has no
//! NATS access and doesn't know the calling session.
use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn nats_gateway_neither_lists_nor_dispatches_create_attachment() -> Result<()> {
    harnx_core::require_nextest();
    let fixture = ToolsetFixture::start("session-create", Some("claim-create"))
        .await?
        .expect("nats-server required");
    for toolset in [&fixture.fs, &fixture.bash, &fixture.sandbox] {
        let names: Vec<_> = toolset.tools().into_iter().map(|spec| spec.name).collect();
        assert!(!names.contains(&"create_attachment".to_string()));
    }

    let error = fixture
        .fs
        .invoke_with_context(ToolInvocation {
            tool: "create_attachment".into(),
            args: json!({"path": "/workspace/page.html"}),
            context: ToolInvocationContext {
                invoking_session_id: Some(harnx_core::session_identity::session_key(
                    Some("coder"),
                    "session-create",
                )),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap_err();
    assert!(matches!(error, ToolInvokeError::Recoverable(_)));
    assert!(
        error
            .to_string()
            .contains("unknown fs tool: create_attachment"),
        "{error}"
    );
    assert!(fixture.caller.calls.lock().is_empty());
    assert!(fixture.api.seen_ids.lock().is_empty());
    Ok(())
}
