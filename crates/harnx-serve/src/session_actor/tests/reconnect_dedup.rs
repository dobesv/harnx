use super::*;
use harnx_core::session::SessionLogEntry;

fn sse_events(body: &str) -> Vec<serde_json::Value> {
    body.split("\n\n")
        .filter_map(|frame| frame.strip_prefix("data: "))
        .map(|json| serde_json::from_str(json).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_http_reconnect_durable_user_id_does_not_append_or_execute_again() {
    harnx_core::require_nextest();
    let binary = live_worker_binary();
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let mut mock = start_serve_smoke_openai().await;
    sandbox.write_mock_openai_client(&mock.api_base);
    sandbox.write_agent_with_front_matter(
        "plain",
        "model: mock:test\nstream: true",
        "Complete the turn.",
    );
    let config = sandbox.config();
    let supervisor = LocalWorkerSupervisor::start_with_worker_binary(binary, create_abort_signal())
        .await
        .unwrap();
    let registry = SessionRegistry::new_with_local_worker_for_tests(config.clone(), supervisor);
    let (serving, base) = http_server(&config, registry).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap();
    let session = format!("dedup-{}", uuid::Uuid::new_v4());
    let path = format!("/v1/agents/plain/sessions/{session}");
    let first = client
        .post(format!("{base}{path}"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .json(
            &json!({"messages":[{"id":"new-input", "role":"user", "content":"one durable turn"}]}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let request = tokio::time::timeout(Duration::from_secs(30), mock.first_request)
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&request).contains("one durable turn"));
    mock.release_first.send(()).unwrap();
    let first_body = first.text().await.unwrap();
    assert!(
        first_body.contains("serve worker completed"),
        "{first_body}"
    );
    assert!(first_body.contains("RUN_FINISHED"), "{first_body}");
    assert!(!first_body.contains("RUN_ERROR"), "{first_body}");

    let log = harnx_runtime::nats_session_log::NatsSessionLog::new(
        config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap(),
        harnx_core::session_identity::session_key(Some("plain"), &session),
    );
    let before = log.load_events_latest_async().await.unwrap();
    let durable_id = durable_user_id(&before);
    // A fresh registry must discover membership from NATS, not an in-memory receipt.
    let (observing, observer_base) =
        http_server(&config, SessionRegistry::new(config.clone())).await;
    let reconnect = || {
        client
            .post(format!("{observer_base}{path}"))
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .json(&json!({"messages":[{
                "id":durable_id, "role":"user", "content":"one durable turn"
            }]}))
    };
    let response = reconnect().send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert_reconnect_hydration(&body, &durable_id);
    assert_eq!(
        serde_json::to_value(log.load_events_latest_async().await.unwrap()).unwrap(),
        serde_json::to_value(&before).unwrap(),
        "reconnect must append neither user prompt nor execution output"
    );
    assert!(matches!(
        mock.second_request.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    observing.shutdown().await.unwrap();

    assert_projection_error_rejects_prompt(&config, &log, &client, &path, &durable_id).await;
    assert!(matches!(
        mock.second_request.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    serving.shutdown().await.unwrap();
    mock.task.abort();
}

fn durable_user_id(before: &[(u64, SessionLogEntry)]) -> String {
    let users: Vec<_> = before
        .iter()
        .filter_map(|(_, entry)| match entry {
            SessionLogEntry::Message {
                id: Some(id),
                role: harnx_core::message::MessageRole::User,
                content,
                ..
            } if content.to_text() == "one durable turn" => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 1, "first run must persist one user prompt");
    crate::ag_ui_sync::wire_message_id(users[0]).to_string()
}

fn assert_reconnect_hydration(body: &str, durable_id: &str) {
    let events = sse_events(body);
    let snapshots: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "MESSAGES_SNAPSHOT")
        .collect();
    assert_eq!(
        snapshots.len(),
        1,
        "dedup must choose promptless hydration: {body}"
    );
    let rows = snapshots[0]["messages"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|row| row["id"] == durable_id).count(), 1);
    assert!(rows
        .iter()
        .any(|row| row["content"] == "serve worker completed"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "RUN_FINISHED")
            .count(),
        1
    );
    assert!(!body.contains("RUN_ERROR"), "{body}");
}

async fn assert_projection_error_rejects_prompt(
    config: &Config,
    log: &harnx_runtime::nats_session_log::NatsSessionLog,
    client: &reqwest::Client,
    path: &str,
    durable_id: &str,
) {
    // Projection failure must reject the request before admitting the trailing user row.
    log.append_event_async(&SessionLogEntry::Unknown)
        .await
        .unwrap();
    let invalid = log.load_events_latest_async().await.unwrap();
    let (invalid_server, invalid_base) =
        http_server(config, SessionRegistry::new(config.clone())).await;
    let response = client
        .post(format!("{invalid_base}{path}"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .json(&json!({"messages":[{"id":durable_id, "role":"user", "content":"one durable turn"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        reqwest::StatusCode::INTERNAL_SERVER_ERROR
    );
    let error = response.text().await.unwrap();
    assert!(error.contains("unsupported or legacy"), "{error}");
    assert_eq!(
        serde_json::to_value(log.load_events_latest_async().await.unwrap()).unwrap(),
        serde_json::to_value(invalid).unwrap()
    );
    invalid_server.shutdown().await.unwrap();
}
