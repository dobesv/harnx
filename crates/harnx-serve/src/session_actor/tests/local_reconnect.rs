use super::*;

async fn http_server(config: &Config, registry: SessionRegistry) -> (crate::ServerHandle, String) {
    let global = Arc::new(harnx_runtime::config::ConfigLock::new(config.clone()));
    let mut server = crate::Server::new(&global, std::path::PathBuf::from("web-assets"));
    server.session_registry = registry;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let serving = Arc::new(server)
        .run(listener, crate::DEFAULT_DRAIN_TIMEOUT)
        .await
        .unwrap();
    (serving, base)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn promptless_http_reconnect_follows_real_worker_and_disconnect_does_not_cancel() {
    harnx_core::require_nextest();
    let binary = live_worker_binary();
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let mock = start_serve_smoke_openai().await;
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
    let original = SessionRegistry::new_with_local_worker_for_tests(config.clone(), supervisor);
    let (serving, base) = http_server(&config, original).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let session = format!("reconnect-{}", uuid::Uuid::new_v4());
    let path = format!("/v1/agents/plain/sessions/{session}");
    let first = client
        .post(format!("{base}{path}"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .json(&json!({"messages":[{"id":"prompt", "role":"user", "content":"blocked turn"}]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), mock.first_request)
        .await
        .unwrap()
        .unwrap();
    drop(first);

    // A different actor registry has no local run task or prompt receipt.
    let observers = SessionRegistry::new(config.clone());
    let (observing, observer_base) = http_server(&config, observers.clone()).await;
    let reconnect = || {
        client
            .post(format!("{observer_base}{path}"))
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .json(&json!({"messages":[]}))
    };
    let response = reconnect()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut body = response.bytes_stream();
    let mut prefix = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !String::from_utf8_lossy(&prefix).contains("MESSAGES_SNAPSHOT") {
            prefix.extend_from_slice(&body.next().await.unwrap().unwrap());
        }
    })
    .await
    .unwrap();
    assert!(!String::from_utf8_lossy(&prefix).contains("RUN_FINISHED"));
    drop(body);

    let js = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let log = harnx_runtime::nats_session_log::NatsSessionLog::new(
        js,
        harnx_core::session_identity::session_key(Some("plain"), &session),
    );
    // Last-subscriber cleanup must drop observation, never publish Cancel.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!log
        .load_events_latest_async()
        .await
        .unwrap()
        .iter()
        .any(|(_, row)| matches!(row, harnx_core::session::SessionLogEntry::Cancel { .. })));
    let response = reconnect()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let result = tokio::spawn(async move { response.text().await.unwrap() });
    mock.release_first.send(()).unwrap();
    let body = tokio::time::timeout(Duration::from_secs(30), result)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        body.matches("\"type\":\"RUN_FINISHED\"").count(),
        1,
        "{body}"
    );
    assert_eq!(
        body.matches("\"type\":\"MESSAGES_SNAPSHOT\"").count(),
        1,
        "{body}"
    );
    assert!(body.contains("serve worker completed"), "{body}");
    assert!(!body.contains("RUN_ERROR"), "{body}");
    assert!(!log
        .load_events_latest_async()
        .await
        .unwrap()
        .iter()
        .any(|(_, row)| matches!(row, harnx_core::session::SessionLogEntry::Cancel { .. })));
    observing.shutdown().await.unwrap();
    serving.shutdown().await.unwrap();
    mock.task.abort();
}
