use super::*;
use ag_ui_core::types::message::Message as AgUiMessage;
use futures_util::StreamExt;
use harnx_runtime::config::LOCAL_CLUSTER_KEY;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_state_is_reconstructed_from_durable_hitl_entries() {
    harnx_core::require_nextest();
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Watch the approval state.");
    let config = sandbox.config();
    let session_id = format!("serve-derived-hitl-{}", uuid::Uuid::new_v4());
    let user = harnx_core::message::Message::new(
        harnx_core::message::MessageRole::User,
        harnx_core::message::MessageContent::Text("approve work".to_string()),
    );
    if !crate::test_support::seed_nats_session(
        &config,
        crate::test_support::NatsSessionSeed {
            agent: "plain",
            session_id: &session_id,
            messages: &[user],
        },
    )
    .await
    {
        return;
    }

    let jetstream = config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .expect("local JetStream");
    let log = harnx_runtime::nats_session_log::NatsSessionLog::new(
        jetstream,
        harnx_core::session_identity::session_key(Some("plain"), &session_id),
    )
    .with_replicas(1);
    log.append_event_async(
        &harnx_core::session::SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "derived-call".to_string(),
            summary: "Approve derived call".to_string(),
            fence_token: 7,
        },
    )
    .await
    .expect("append approval request");

    for _ in 0..2 {
        let registry = SessionRegistry::new(config.clone());
        let handle = registry.get_or_spawn(key("plain", &session_id));
        let info = get_info(&handle).await;
        let SessionState::AwaitingApproval { pending } = info.state else {
            panic!("expected an approval gate reconstructed from the log");
        };
        assert_eq!(pending.metadata["type"], "interrupt");
        assert_eq!(
            pending.metadata["interrupts"][0]["toolCallId"],
            "derived-call"
        );
    }

    log.append_event_async(
        &harnx_core::session::SessionLogEntry::HitlApprovalDecision {
            tool_call_id: "derived-call".to_string(),
            approved: true,
            note: None,
            fence_token: 8,
        },
    )
    .await
    .expect("append approval decision");
    let replacement = SessionRegistry::new(config);
    let handle = replacement.get_or_spawn(key("plain", &session_id));
    assert_eq!(get_info(&handle).await.state, SessionState::Pending);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_load_uses_worker_lease_to_keep_tool_call_pending() {
    harnx_core::require_nextest();
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Watch the active session.");
    let config = sandbox.config();
    let session_id = format!("serve-leased-history-{}", uuid::Uuid::new_v4());
    let Some(lease) = seed_leased_pending_tool_call(&config, &session_id).await else {
        return;
    };

    let (active, _entries) = crate::load_nats_session(
        &config,
        &crate::session_actor::ResolvedAgentTarget::local("plain"),
        &session_id,
    )
    .await
    .expect("load active session");
    let active_tool = active.messages.last().expect("pending tool message");
    let harnx_core::message::MessageContent::ToolCalls(active_calls) = &active_tool.content else {
        panic!("expected pending tool-call content");
    };
    assert!(harnx_runtime::config::session::is_pending_tool_result(
        &active_calls.tool_results[0]
    ));
    assert_eq!(
        crate::transcript_snapshot::history_messages_for_snapshot(&active.messages).len(),
        2,
        "active snapshot should contain user + assistant tool call, without a result"
    );

    lease.release().await.expect("release test lease");
    let (interrupted, _entries) = crate::load_nats_session(
        &config,
        &crate::session_actor::ResolvedAgentTarget::local("plain"),
        &session_id,
    )
    .await
    .expect("load interrupted session");
    let harnx_core::message::MessageContent::ToolCalls(interrupted_calls) = &interrupted
        .messages
        .last()
        .expect("interrupted tool message")
        .content
    else {
        panic!("expected interrupted tool-call content");
    };
    assert!(!harnx_runtime::config::session::is_pending_tool_result(
        &interrupted_calls.tool_results[0]
    ));
    assert_eq!(
        crate::transcript_snapshot::history_messages_for_snapshot(&interrupted.messages).len(),
        3,
        "interrupted snapshot should include the synthetic lost result"
    );
}

async fn seed_leased_pending_tool_call(
    config: &Config,
    session_id: &str,
) -> Option<harnx_runtime::nats_lease::NatsSessionLease> {
    let user = Message::new(
        harnx_core::message::MessageRole::User,
        harnx_core::message::MessageContent::Text("start work".to_string()),
    );
    if !crate::test_support::seed_nats_session(
        config,
        crate::test_support::NatsSessionSeed {
            agent: "plain",
            session_id,
            messages: &[user],
        },
    )
    .await
    {
        return None;
    }

    let jetstream = config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .expect("local JetStream");
    let log = harnx_runtime::nats_session_log::NatsSessionLog::new(
        jetstream.clone(),
        harnx_core::session_identity::session_key(Some("plain"), session_id),
    )
    .with_replicas(1);
    log.append_event_async(&harnx_core::session::SessionLogEntry::ToolCalls {
        text: "still working".to_string(),
        thought: None,
        calls: vec![ToolCall::new(
            "long_running_tool".to_string(),
            json!({"task": "work"}),
            Some("call-pending".to_string()),
            None,
        )],
        timestamp: None,
        fence_token: Some(1),
    })
    .await
    .expect("append pending tool call");
    Some(
        harnx_runtime::nats_lease::NatsSessionLease::acquire(
            harnx_runtime::nats_lease::NatsLeaseAcquireParams {
                jetstream,
                session_id: &harnx_core::session_identity::session_key(Some("plain"), session_id),
                worker_id: "worker-history-test".to_string(),
                generation: 1,
                config: harnx_runtime::nats_lease::NatsLeaseConfig::default(),
                session_metadata: None,
            },
        )
        .await
        .expect("acquire test lease")
        .expect("test lease must be available"),
    )
}

fn nats_server_available() -> bool {
    std::process::Command::new(
        std::env::var_os("NATS_SERVER_BIN").unwrap_or_else(|| "nats-server".into()),
    )
    .arg("--version")
    .output()
    .is_ok()
}

fn live_worker_binary() -> Option<std::path::PathBuf> {
    if !nats_server_available() {
        eprintln!("skipping serve NATS smoke: nats-server not available");
        return None;
    }
    match harnx_runtime::local_orchestrator::resolve_worker_binary() {
        Ok(binary) => Some(binary),
        Err(error) => {
            eprintln!("skipping serve NATS smoke: {error:#}");
            None
        }
    }
}

async fn reserve_session(config: &Config, agent: &str) -> String {
    let scoped = Arc::new(harnx_runtime::config::ConfigLock::new(config.clone()));
    scoped
        .write()
        .use_agent_by_name(agent)
        .expect("scope agent");
    Config::reserve_new_session_id(&scoped)
        .await
        .expect("reserve session")
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let read = socket.read(&mut buffer).await.expect("read mock request");
        if read == 0 {
            return request;
        }
        request.extend_from_slice(&buffer[..read]);
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..end]);
            let length = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if request.len() >= end + 4 + length {
                return request;
            }
        }
    }
}

struct ServeSmokeOpenAi {
    api_base: String,
    first_request: tokio::sync::oneshot::Receiver<Vec<u8>>,
    release_first: tokio::sync::oneshot::Sender<()>,
    second_request: tokio::sync::oneshot::Receiver<Vec<u8>>,
    task: tokio::task::JoinHandle<()>,
}

async fn start_serve_smoke_openai() -> ServeSmokeOpenAi {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock OpenAI");
    let address = listener.local_addr().expect("mock address");
    let (first_tx, first_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (second_tx, second_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut first, _) = listener.accept().await.expect("first model request");
        let request = read_http_request(&mut first).await;
        let _ = first_tx.send(request);
        let _ = release_rx.await;
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"serve worker completed\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(), body
        );
        first
            .write_all(response.as_bytes())
            .await
            .expect("first response");

        let (mut second, _) = listener.accept().await.expect("second model request");
        let request = read_http_request(&mut second).await;
        let _ = second_tx.send(request);
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    ServeSmokeOpenAi {
        api_base: format!("http://{address}/v1"),
        first_request: first_rx,
        release_first: release_tx,
        second_request: second_rx,
        task,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_replays_prompt_queued_during_active_run() {
    harnx_core::require_nextest();
    let Some(binary) = live_worker_binary() else {
        return;
    };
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
        .expect("start local worker");
    let registry = SessionRegistry::new_with_local_worker_for_tests(config, supervisor);
    let session_id = format!("serve-nats-replay-{}", uuid::Uuid::new_v4());
    let handle = registry.get_or_spawn(key("plain", &session_id));
    let _events = subscribe(&handle).await.events;

    assert!(matches!(
        prompt(&handle, "first prompt").await,
        PromptResult::Accepted { .. }
    ));
    mock.first_request
        .await
        .expect("first mock request notifier dropped");
    let queued_id = match prompt(&handle, "queued follow-up").await {
        PromptResult::Enqueued {
            message_id: Some(id),
            ..
        } => id,
        other => panic!("expected an enqueued prompt with a durable message ID, got {other:?}"),
    };
    assert!(subscribe(&handle)
        .await
        .snapshot
        .messages
        .iter()
        .any(|message| {
            matches!(message, AgUiMessage::User { id, content, .. }
            if id.to_string() == queued_id && content == "queued follow-up")
        }));
    assert!(
        tokio::time::timeout(Duration::from_millis(250), &mut mock.second_request)
            .await
            .is_err(),
        "queued prompt started before active run completed"
    );

    let _ = mock.release_first.send(());
    let second_request = tokio::time::timeout(Duration::from_secs(15), mock.second_request)
        .await
        .expect("queued NATS session turn did not reach worker")
        .expect("second mock request notifier dropped");
    assert!(
        String::from_utf8_lossy(&second_request).contains("queued follow-up"),
        "second model request did not contain queued prompt"
    );
    cancel(&handle).await;
    mock.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frontend_owner_elects_local_broker_despite_operator_env() {
    harnx_core::require_nextest();
    if !nats_server_available() {
        eprintln!("skipping serve NATS owner test: nats-server not available");
        return;
    }
    let _sandbox = TestConfigSandbox::new();
    // SAFETY: TestConfigSandbox serializes environment-mutating serve tests and
    // restores both variables when dropped.
    unsafe {
        std::env::set_var("HARNX_NATS_URL", "tls://operator.invalid:4222");
        std::env::set_var("HARNX_NATS_TOKEN", "operator-token");
    }
    let ports_file = harnx_core::config_paths::nats_runtime_ports_file();
    assert!(
        !ports_file.exists(),
        "isolated sandbox unexpectedly contains a NATS ports file"
    );

    crate::ensure_frontend_nats_owner(LOCAL_CLUSTER_KEY)
        .await
        .expect("elect frontend-owned local NATS broker");
    assert!(
        ports_file.is_file(),
        "frontend owner election did not write the local NATS ports file"
    );

    let server = harnx_runtime::nats_local_server::ensure_shared_server()
        .await
        .expect("join elected local NATS broker");
    assert!(
        server.url.starts_with("nats://"),
        "elected broker was not a local plaintext endpoint: {}",
        server.url
    );
    assert_ne!(server.url, "tls://operator.invalid:4222");
    let client = async_nats::ConnectOptions::new()
        .token(server.token.clone())
        .connect(&server.url)
        .await
        .expect("connect to elected local NATS broker");
    client
        .flush()
        .await
        .expect("flush elected local NATS broker connection");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_local_turn_completes_with_operator_env_present() {
    harnx_core::require_nextest();
    let Some(binary) = live_worker_binary() else {
        return;
    };
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    // SAFETY: TestConfigSandbox serializes environment-mutating serve tests and
    // restores both variables when dropped.
    unsafe {
        std::env::set_var("HARNX_NATS_URL", "tls://operator.invalid:4222");
        std::env::set_var("HARNX_NATS_TOKEN", "operator-token");
    }
    let mock = start_serve_smoke_openai().await;
    sandbox.write_mock_openai_client(&mock.api_base);
    sandbox.write_agent_with_front_matter(
        "plain",
        "model: mock:test\nstream: true",
        "Complete the turn.",
    );
    let mut config = sandbox.config();
    config.apply_frontend_nats_routing();
    // This pre-seeded supervisor path covers an end-to-end __local__ turn with
    // operator env present. Lazy serve owner election is tested separately above.
    let supervisor = LocalWorkerSupervisor::start_with_worker_binary(binary, create_abort_signal())
        .await
        .expect("start local worker");
    let registry = SessionRegistry::new_with_local_worker_for_tests(config, supervisor);
    let session_id = format!("serve-local-operator-env-{}", uuid::Uuid::new_v4());
    let handle = registry.get_or_spawn(key("plain", &session_id));
    let mut events = subscribe(&handle).await.events;

    assert!(matches!(
        prompt(&handle, "operator env must be ignored").await,
        PromptResult::Accepted { .. }
    ));
    let request = tokio::time::timeout(Duration::from_secs(15), mock.first_request)
        .await
        .expect("local NATS session turn did not reach worker")
        .expect("first mock request notifier dropped");
    assert!(
        String::from_utf8_lossy(&request).contains("operator env must be ignored"),
        "model request did not contain prompt"
    );

    let _ = mock.release_first.send(());
    assert_first_turn_streamed_and_finished(&mut events).await;
    mock.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserved_session_accepts_events_and_rpc_prompt_before_header_exists() {
    harnx_core::require_nextest();
    let Some(_binary) = live_worker_binary() else {
        return;
    };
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
    let session_id = reserve_session(&config, "plain").await;

    let target = crate::session_routes::AgentSessionRef::local("plain", &session_id);
    let (event_stream, read_sub) = crate::session_routes::attach_agent_session(&config, target)
        .await
        .expect("reserved session event route");
    assert_eq!(event_stream.cut().upper_sequence(), 0);
    let mut updates = Box::pin(crate::session_routes::session_observer_updates(
        event_stream,
        read_sub,
    ));

    // Exercise production's lazy worker startup after the browser has already
    // attached, rather than injecting an already-ready worker into the registry.
    let registry = SessionRegistry::new(config.clone());
    let response = crate::ag_ui_rpc::handle_ag_ui_rpc_bytes(
        http::Method::POST,
        "plain",
        &session_id,
        bytes::Bytes::from(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session/prompt",
                "params": { "text": "reserved prompt" }
            })
            .to_string(),
        ),
        &config,
        &registry,
        crate::ag_ui_rpc::PersistenceKind::Nats,
    )
    .await
    .expect("reserved session prompt response");
    assert_eq!(response.status(), http::StatusCode::OK);

    let update = tokio::time::timeout(Duration::from_secs(15), updates.next())
        .await
        .expect("session update timeout")
        .expect("session update stream ended")
        .expect("session update body failed");
    assert!(
        String::from_utf8_lossy(&update).starts_with("event: session-updated\n"),
        "unexpected session update: {}",
        String::from_utf8_lossy(&update)
    );

    mock.first_request
        .await
        .expect("first mock request notifier dropped");
    let handle = registry.get_or_spawn(key("plain", &session_id));
    let mut events = subscribe(&handle).await.events;
    let _ = mock.release_first.send(());
    assert_first_turn_streamed_and_finished(&mut events).await;
    mock.task.abort();
}

async fn assert_first_turn_streamed_and_finished(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
) {
    let saw_chunk = tokio::time::timeout(Duration::from_secs(15), async {
        let mut saw_chunk = false;
        loop {
            match events.recv().await.expect("first turn event") {
                Event::TextMessageContent(_) => saw_chunk = true,
                Event::RunFinished(_) => return saw_chunk,
                Event::RunError(error) => panic!("first run failed: {}", error.message),
                _ => {}
            }
        }
    })
    .await
    .expect("first serve NATS turn timeout");
    assert!(saw_chunk, "NATS advisory did not reach AG-UI text stream");
}

async fn wait_for_interrupted_run(events: &mut tokio::sync::broadcast::Receiver<Event>) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("interrupted turn event") {
                Event::RunFinished(_) => return,
                Event::RunError(error) => panic!("interrupted run failed: {}", error.message),
                _ => {}
            }
        }
    })
    .await
    .expect("interrupted serve NATS turn did not finish");
}

async fn assert_cancel_reached_worker(config: &harnx_runtime::config::Config, session_id: &str) {
    let jetstream = config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .expect("local JetStream");
    let entries = harnx_runtime::nats_session_log::NatsSessionLog::new(
        jetstream,
        harnx_core::session_identity::session_key(Some("plain"), session_id),
    )
    .load_events_async()
    .await
    .expect("load cancelled session");
    assert!(
        entries
            .iter()
            .any(|(_, entry)| matches!(entry, harnx_core::session::SessionLogEntry::Cancel { .. })),
        "web cancel did not reach worker control listener"
    );
    let raw = entries
        .into_iter()
        .map(|(seq, entry)| (seq as usize, entry))
        .collect::<Vec<_>>();
    let restored =
        harnx_runtime::config::session::replay_log_entries_for_external(&raw, session_id, false)
            .expect("replay cancelled serve session");
    let user_texts = restored
        .messages
        .iter()
        .filter(|message| message.role.is_user())
        .map(|message| message.content.to_text())
        .filter(|text| !text.starts_with(harnx_runtime::config::session::RUNTIME_NOTE_PREFIX))
        .collect::<Vec<_>>();
    assert_eq!(user_texts, ["first prompt", "cancel this prompt"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_local_nats_smoke_streams_sse_events_and_cancel_publishes_control() {
    harnx_core::require_nextest();
    let Some(binary) = live_worker_binary() else {
        return;
    };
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
        .expect("start local worker");
    let registry = SessionRegistry::new_with_local_worker_for_tests(config.clone(), supervisor);
    let session_id = format!("serve-nats-smoke-{}", uuid::Uuid::new_v4());
    let handle = registry.get_or_spawn(key("plain", &session_id));
    let mut events = subscribe(&handle).await.events;

    assert!(matches!(
        prompt(&handle, "first prompt").await,
        PromptResult::Accepted { .. }
    ));
    mock.first_request
        .await
        .expect("first mock request notifier dropped");
    let _ = mock.release_first.send(());
    assert_first_turn_streamed_and_finished(&mut events).await;

    assert!(matches!(
        prompt(&handle, "cancel this prompt").await,
        PromptResult::Accepted { .. }
    ));
    tokio::time::timeout(Duration::from_secs(30), mock.second_request)
        .await
        .expect("worker did not start cancellable request")
        .expect("mock request notifier dropped");
    cancel(&handle).await;
    wait_for_interrupted_run(&mut events).await;
    assert_cancel_reached_worker(&config, &session_id).await;
    mock.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_live_sse_timeout_emits_run_error() {
    assert_local_live_sse_interrupt(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_live_sse_manual_cancel_emits_run_finished() {
    assert_local_live_sse_interrupt(false).await;
}

async fn assert_local_live_sse_interrupt(timeout: bool) {
    use http_body_util::BodyExt;
    harnx_core::require_nextest();
    let Some(binary) = live_worker_binary() else {
        return;
    };
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let mock = start_serve_smoke_openai().await;
    sandbox.write_mock_openai_client(&mock.api_base);
    sandbox.write_agent_with_front_matter(
        "plain",
        "model: mock:test\nstream: true\nrun_limits:\n  timeout_secs: 600",
        "Complete the turn.",
    );
    let config = sandbox.config();
    let supervisor = LocalWorkerSupervisor::start_with_worker_binary(binary, create_abort_signal())
        .await
        .expect("start local worker");
    let registry = SessionRegistry::new_with_local_worker_for_tests(config.clone(), supervisor);
    let session_id = format!("local-sse-interrupt-{}", uuid::Uuid::new_v4());
    let response = crate::ag_ui::ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        &session_id,
        &serde_json::to_vec(&json!({
            "messages": [{"id": "input", "role": "user", "content": "wait for interrupt"}],
            "timeout_secs": 120,
        }))
        .unwrap(),
        None,
    )
    .await
    .expect("open local SSE");
    tokio::time::timeout(Duration::from_secs(30), mock.first_request)
        .await
        .expect("worker reached gated model request")
        .unwrap();
    let log = assert_live_timeout_admission(&config, &session_id).await;
    // Use the worker's durable timeout receipt instead of waiting for wall time.
    // The model gate proves this is a live local follow, not history replay.
    if timeout {
        log.append_event_async(&harnx_core::session::SessionLogEntry::cancel_request(
            "deadline-stop".into(),
            crate::test_support::timeout_terminal_message(),
        ))
        .await
        .unwrap();
    } else {
        cancel(&registry.get_or_spawn(key("plain", &session_id))).await;
    }
    let body = tokio::time::timeout(Duration::from_secs(30), response.into_body().collect())
        .await
        .expect("SSE must close after interrupt")
        .unwrap()
        .to_bytes();
    crate::test_support::assert_sse_interrupt_terminal(&body, timeout);
    mock.task.abort();
}

async fn assert_live_timeout_admission(
    config: &Config,
    session_id: &str,
) -> harnx_runtime::nats_session_log::NatsSessionLog {
    let jetstream = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let storage = harnx_core::session_identity::session_key(Some("plain"), session_id);
    let log =
        harnx_runtime::nats_session_log::NatsSessionLog::new(jetstream.clone(), storage.clone());
    let entries = log.load_events_latest_async().await.unwrap();
    let metadata =
        harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1)
            .await
            .unwrap();
    let admission = metadata
        .active_admission(&storage, &entries)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        admission.timeout_secs,
        Some(120),
        "AG-UI timeout reaches durable admission"
    );
    log
}
