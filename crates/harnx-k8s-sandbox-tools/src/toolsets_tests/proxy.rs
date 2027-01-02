use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn proxy_requires_or_resolves_an_ambient_session_binding() -> Result<()> {
    harnx_core::require_nextest();
    let Some(fixture) = ToolsetFixture::start("session-1", Some("claim-ambient")).await? else {
        return Ok(());
    };

    let missing = fixture
        .bash
        .invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "pwd"}),
            context: ToolInvocationContext::default(),
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap_err();
    assert!(matches!(missing, ToolInvokeError::Recoverable(_)));
    assert!(missing.to_string().contains("call sandbox_connect"));

    let result = fixture
        .bash
        .invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "pwd"}),
            context: ToolInvocationContext {
                call_id: "call-1".to_string(),
                invoking_session_id: Some(harnx_core::session_identity::session_key(
                    Some("coder"),
                    "session-1",
                )),
                capabilities: BTreeSet::from([
                    harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE.to_string(),
                ]),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();

    assert_eq!(result["content"][0]["text"], "proxied");
    assert_eq!(fixture.api.seen_ids.lock().as_slice(), ["claim-ambient"]);
    // Two bumps: pre-wake (before waiting) + post-ready (after pod is ready)
    assert_eq!(
        fixture.api.activity.lock().as_slice(),
        ["claim-ambient", "claim-ambient"]
    );
    {
        let calls = fixture.caller.calls.lock();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].sandbox_id, "claim-ambient");
        assert_eq!(calls[0].endpoint, "http://10.0.0.8:3002/mcp");
        assert_eq!(calls[0].tool, "exec");
        assert_eq!(
            calls[0].args,
            Map::from_iter([("command".to_string(), json!("pwd"))])
        );
        assert!(calls[0]
            .capabilities
            .contains(harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn structured_result_capability_reaches_the_pod_call() -> Result<()> {
    harnx_core::require_nextest();
    let Some(fixture) = ToolsetFixture::start("session-1", Some("claim-ambient")).await? else {
        return Ok(());
    };
    let context = ToolInvocationContext {
        call_id: "call-structured".to_string(),
        invoking_session_id: Some(harnx_core::session_identity::session_key(
            Some("coder"),
            "session-1",
        )),
        capabilities: BTreeSet::from([harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string()]),
        ..Default::default()
    };
    fixture
        .bash
        .invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "pwd"}),
            context,
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();

    let calls = fixture.caller.calls.lock();
    assert!(calls[0]
        .capabilities
        .contains(harnx_toolset::CAPABILITY_STRUCTURED_RESULT));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_explicit_override_is_one_call_and_not_forwarded() -> Result<()> {
    let Some(fixture) = ToolsetFixture::start("session-1", Some("claim-ambient")).await? else {
        return Ok(());
    };
    fixture
        .bash
        .invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "pwd", "sandbox_id": "claim-explicit"}),
            context: ToolInvocationContext {
                call_id: "call-explicit".to_string(),
                invoking_session_id: Some(harnx_core::session_identity::session_key(
                    Some("coder"),
                    "session-1",
                )),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();

    let calls = fixture.caller.calls.lock();
    assert_eq!(calls[0].sandbox_id, "claim-explicit");
    assert!(!calls[0].args.contains_key("sandbox_id"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_forwards_cancellation_after_the_mcp_call_starts() -> Result<()> {
    harnx_core::require_nextest();
    let Some(fixture) = ToolsetFixture::start("session-cancel", Some("claim-cancel")).await? else {
        return Ok(());
    };
    fixture
        .caller
        .wait_for_cancellation
        .store(true, Ordering::SeqCst);
    let call_started = fixture.caller.call_started.notified();
    let cancel = CancellationToken::new();
    let invocation_cancel = cancel.clone();
    let bash = fixture.bash.clone();
    let call = tokio::spawn(async move {
        bash.invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "sleep 30"}),
            context: ToolInvocationContext {
                call_id: "call-cancel".to_string(),
                invoking_session_id: Some(harnx_core::session_identity::session_key(
                    Some("coder"),
                    "session-cancel",
                )),
                ..Default::default()
            },
            cancel: invocation_cancel,
        })
        .await
    });

    call_started.await;
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(1), call)
        .await??
        .unwrap_err();

    assert!(matches!(error, ToolInvokeError::Fatal(_)));
    assert!(fixture.caller.cancellation_observed.load(Ordering::SeqCst));
    Ok(())
}

#[tokio::test]
async fn heartbeat_cancellation_does_not_drop_mcp_stop_waiter() -> Result<()> {
    harnx_core::require_nextest();
    let Some(fixture) = ToolsetFixture::start("session-heartbeat", None).await? else {
        return Ok(());
    };
    // The broker uses real time. Pause only after its I/O has completed so
    // auto-advance cannot expire setup requests before NATS answers them.
    tokio::time::pause();
    fixture.api.hold_activity.store(true, Ordering::SeqCst);
    fixture
        .caller
        .wait_for_cancellation
        .store(true, Ordering::SeqCst);
    fixture
        .caller
        .hold_after_cancellation
        .store(true, Ordering::SeqCst);
    let activity_started = fixture.api.activity_started.notified();
    let gateway = Gateway {
        manager: SandboxManager::new(fixture.api.clone(), SandboxManagerConfig::default()),
        caller: fixture.caller.clone(),
        attachments: FileAttachmentStore::new(fixture.metadata.jetstream().clone(), 1),
        metadata: fixture.metadata.clone(),
        bash_mcp_port: 3002,
        sandbox_toolset_name: "sandbox".to_string(),
    };
    let cancel = CancellationToken::new();
    let call_cancel = cancel.clone();
    let call = tokio::spawn(async move {
        gateway
            .call_with_activity_heartbeat(
                "claim-heartbeat",
                "http://10.0.0.8:3002/mcp",
                "exec",
                Map::new(),
                BTreeSet::new(),
                call_cancel,
            )
            .await
    });

    activity_started.await;
    cancel.cancel();
    while !fixture.caller.cancellation_observed.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }
    tokio::task::yield_now().await;
    assert!(
        !call.is_finished(),
        "heartbeat dropped MCP cancellation waiter"
    );

    fixture.caller.finish_cancelled_call.notify_one();
    let error = call.await?.unwrap_err();
    assert_eq!(error.kind, McpCallErrorKind::Cancelled);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn bash_routes_to_3002_and_fs_routes_to_3003() -> Result<()> {
    harnx_core::require_nextest();
    let Some(fixture) = ToolsetFixture::start("session-routing", Some("claim-routing")).await?
    else {
        return Ok(());
    };

    // Call bash tool "exec"
    fixture
        .bash
        .invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "pwd"}),
            context: ToolInvocationContext {
                call_id: "call-bash".to_string(),
                invoking_session_id: Some(harnx_core::session_identity::session_key(
                    Some("coder"),
                    "session-routing",
                )),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();

    // The gateway supplies the schema and forwards the mode to the pod.
    let grep = fixture
        .fs
        .tools()
        .into_iter()
        .find(|s| s.name == "grep")
        .unwrap();
    assert!(grep.input_schema["properties"]["mode"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .any(|mode| mode == "ranked"));
    let args = json!({"path": "/workspace", "pattern": "folder move", "mode": "ranked"});
    fixture
        .fs
        .invoke_with_context(ToolInvocation {
            tool: "grep".to_string(),
            args: args.clone(),
            context: ToolInvocationContext {
                call_id: "call-fs".to_string(),
                capabilities: BTreeSet::from([
                    harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string()
                ]),
                invoking_session_id: Some(harnx_core::session_identity::session_key(
                    Some("coder"),
                    "session-routing",
                )),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();

    // Verify routing
    let calls = fixture.caller.calls.lock();
    assert_eq!(calls.len(), 2);

    // Bash call
    assert_eq!(calls[0].sandbox_id, "claim-routing");
    assert_eq!(calls[0].endpoint, "http://10.0.0.8:3002/mcp");
    assert_eq!(calls[0].tool, "exec");

    // FS call
    assert_eq!(calls[1].sandbox_id, "claim-routing");
    assert_eq!(calls[1].endpoint, "http://10.0.0.8:3003/mcp");
    assert_eq!(calls[1].tool, "grep");
    assert_eq!(&calls[1].args, args.as_object().unwrap());
    assert!(calls[1]
        .capabilities
        .contains(harnx_toolset::CAPABILITY_STRUCTURED_RESULT));

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_name_override_does_not_change_upstream_endpoint() -> Result<()> {
    harnx_core::require_nextest();
    let names = SandboxToolsetNames {
        bash: "review".to_string(),
        fs: "workspace".to_string(),
        sandbox: "review_sandbox".to_string(),
    };
    let Some(fixture) =
        ToolsetFixture::start_with_names("session-named", Some("claim-named"), names).await?
    else {
        return Ok(());
    };

    assert_eq!(fixture.bash.name(), "review");
    assert_eq!(fixture.fs.name(), "workspace");
    assert_eq!(fixture.sandbox.name(), "review_sandbox");

    fixture
        .bash
        .invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "pwd"}),
            context: ToolInvocationContext {
                call_id: "call-named".to_string(),
                invoking_session_id: Some(harnx_core::session_identity::session_key(
                    Some("coder"),
                    "session-named",
                )),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await?;

    let calls = fixture.caller.calls.lock();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].endpoint, "http://10.0.0.8:3002/mcp");
    assert_eq!(calls[0].tool, "exec");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_binding_uses_effective_sandbox_toolset_name() -> Result<()> {
    harnx_core::require_nextest();
    let names = SandboxToolsetNames {
        bash: "review".to_string(),
        fs: "workspace".to_string(),
        sandbox: "review_sandbox".to_string(),
    };
    let Some(fixture) = ToolsetFixture::start_with_names("session-unbound", None, names).await?
    else {
        return Ok(());
    };

    let error = fixture
        .bash
        .invoke_with_context(ToolInvocation {
            tool: "exec".to_string(),
            args: json!({"command": "pwd"}),
            context: ToolInvocationContext::default(),
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap_err();

    assert!(error
        .to_string()
        .contains("call review_sandbox_connect or provide sandbox_id"));
    Ok(())
}

#[path = "proxy/attachment_write.rs"]
mod attachment_write;

#[path = "proxy/attachment_create.rs"]
mod attachment_create;
