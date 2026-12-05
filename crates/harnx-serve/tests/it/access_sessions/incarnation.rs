use super::*;

const PRIVATE_CHALLENGE: &str = "https://private.invalid/connect/previous-owner-secret";

#[tokio::test]
async fn access_nats_recreated_session_never_returns_previous_owner_pending_state() -> Result<()> {
    let f = fixture(true).await?.context("R2 requires real NATS")?;
    let id = "owned1";
    let storage = harnx_core::session_identity::session_key(Some("allowed"), id);
    let log = NatsSessionLog::new(f.jetstream.clone(), storage.clone()).with_replicas(1);
    let round = log
        .append_event_async(&SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![harnx_core::tool::ToolCall::new(
                "connect".into(),
                json!({}),
                Some("old-tool".into()),
                None,
            )],
            timestamp: None,
            fence_token: None,
        })
        .await?;
    log.append_event_async(&SessionLogEntry::InteractionRequested {
        tool_round_seq: round,
        tool_call_id: "old-tool".into(),
        interaction_id: "old-interaction".into(),
        producer: "tool:connect".into(),
        step_path: vec![],
        key: "connect".into(),
        kind: "url".into(),
        payload: json!({"url": PRIVATE_CHALLENGE}),
        summary: "Previous owner's connection".into(),
        chain_version: "v1".into(),
        checkpoint: "private".into(),
        fence_token: 1,
    })
    .await?;
    log.append_event_async(&SessionLogEntry::SuspensionReady {
        tool_round_seq: round,
        pending: vec!["old-interaction".into()],
        fence_token: 1,
    })
    .await?;
    let old = f.session(id, "alice").rpc("session/get").await?;
    assert_eq!(old["result"]["state"]["status"], "awaiting_approval");
    assert!(old["result"]["state"]
        .to_string()
        .contains(PRIVATE_CHALLENGE));

    // Simulate deletion on another replica: this process's registry stays alive.
    f.jetstream
        .delete_stream(harnx_runtime::nats_session_log::stream_name_for_session(
            &storage,
        ))
        .await?;
    f.store.purge_session_prefix(&storage).await?;
    f.store
        .create(&SessionMetadata::new(
            id,
            SessionInitializer::named("allowed", Default::default()).with_user_id("bob"),
        ))
        .await?;
    log.append_event_async(&SessionLogEntry::Message {
        id: Some("new-owner-message".into()),
        role: MessageRole::Assistant,
        content: MessageContent::Text("New owner history".into()),
        timestamp: None,
        fence_token: None,
    })
    .await?;

    let hidden = f
        .session(id, "alice")
        .request(Method::POST, "")
        .json(&json!({"jsonrpc":"2.0", "id":1, "method":"session/get", "params":{}}))
        .send()
        .await?;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    // Critically, check state independently of transcript reconstruction: an old
    // cut can fail materialization while its cached pending payload still leaks.
    let first = f.session(id, "bob").rpc("session/get").await?;
    assert_eq!(first["result"]["state"]["status"], "idle", "{first}");
    assert!(!first.to_string().contains(PRIVATE_CHALLENGE), "{first}");
    assert!(!first.to_string().contains("old-interaction"), "{first}");

    let fresh = f.session(id, "bob").rpc("session/get").await?;
    assert_eq!(fresh["result"]["state"]["status"], "idle");
    assert!(fresh.to_string().contains("New owner history"), "{fresh}");
    let mut response = f
        .session(id, "bob")
        .request(Method::POST, "")
        .header("accept", "text/event-stream")
        .json(&json!({"messages":[], "tools":[], "context":[], "forwardedProps":{}}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let events = read_sse_until(&mut response, "RUN_FINISHED").await?;
    assert!(events.contains("MESSAGES_SNAPSHOT"), "{events}");
    assert!(events.contains("New owner history"), "{events}");
    assert!(!events.contains(PRIVATE_CHALLENGE), "{events}");
    Ok(())
}
