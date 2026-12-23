use crate::common;

use anyhow::Result;
use common::spawn_nats_server;
use harnx_core::{
    message::{MessageContent, MessageRole},
    require_nextest,
    session::{SessionLogEntry, ToolOutput},
    session_reconstruct::{reconstruct_state, TurnStatus},
    tool::ToolCall,
};
use harnx_runtime::{
    config::Config,
    nats_session_log::{stream_name_for_session, NatsSessionLog},
};
use serde_json::json;

#[tokio::test]
async fn session_stream_creation_uses_configured_replicas() -> Result<()> {
    require_nextest();

    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client);

    let absent_session = "replicas-read-only-absent";
    let absent_stream = stream_name_for_session(absent_session);
    let entries = NatsSessionLog::new(jetstream.clone(), absent_session)
        .load_events_async()
        .await?;
    assert!(entries.is_empty());
    let error = match jetstream.get_stream(&absent_stream).await {
        Ok(_) => panic!("read-only session log created absent stream '{absent_stream}'"),
        Err(error) => error,
    };
    match error.kind() {
        async_nats::jetstream::context::GetStreamErrorKind::JetStream(error) => {
            assert_eq!(
                error.kind(),
                async_nats::jetstream::ErrorCode::STREAM_NOT_FOUND
            );
        }
        kind => panic!("expected STREAM_NOT_FOUND after read-only load, got {kind:?}"),
    }

    let single_replica_session = "replicas-one";
    let single_replica_stream = stream_name_for_session(single_replica_session);
    let entries = NatsSessionLog::new_with_replicas(jetstream.clone(), single_replica_session, 1)
        .load_events_async()
        .await?;
    assert!(entries.is_empty());
    let mut stream = jetstream.get_stream(&single_replica_stream).await?;
    let info = stream.info().await?;
    assert_eq!(
        info.config.num_replicas, 1,
        "configured replica count must reach the created session stream"
    );

    let error = NatsSessionLog::new_with_replicas(jetstream, "replicas-three", 3)
        .load_events_async()
        .await
        .expect_err("a three-replica stream must fail on a non-clustered server");
    let error = format!("{error:#}");
    assert!(
        error.contains("with 3 replicas"),
        "creation context must report the requested replica count: {error}"
    );
    assert!(
        error.contains("replicas > 1 not supported in non-clustered mode"),
        "server must reject the requested three replicas rather than silently creating R1: {error}"
    );

    Ok(())
}

/// The reply a JetStream API gives for a stream that doesn't exist.
fn stream_not_found() -> bytes::Bytes {
    serde_json::to_vec(
        &json!({"error": {"code": 404, "err_code": 10059, "description": "stream not found"}}),
    )
    .unwrap()
    .into()
}

/// Whether `subject` asks a JetStream API for the session metadata bucket.
/// Answering it with [`stream_not_found`] makes every session a legacy one
/// with no record, so a read goes on to its log stream.
fn asks_for_metadata_bucket(subject: &str) -> bool {
    subject.ends_with(".STREAM.INFO.KV_harnx_sessions")
}

#[tokio::test]
async fn read_only_session_log_propagates_non_not_found_errors() -> Result<()> {
    use futures_util::StreamExt;
    require_nextest();

    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let mut requests = client
        .subscribe("UNREACHABLE_JETSTREAM_API.STREAM.INFO.KV_harnx_sessions")
        .await?;
    client.flush().await?;
    let responder_client = client.clone();
    let responder = tokio::spawn(async move {
        while let Some(request) = requests.next().await {
            responder_client
                .publish(request.reply.unwrap(), stream_not_found())
                .await
                .unwrap();
        }
    });
    let jetstream = async_nats::jetstream::with_prefix(client, "UNREACHABLE_JETSTREAM_API");
    let result = NatsSessionLog::new(jetstream, "read-only-request-error")
        .load_events_async()
        .await;
    responder.abort();

    let error = result.expect_err("a non-STREAM_NOT_FOUND lookup error must propagate");
    assert!(
        format!("{error:#}").contains("Failed to open existing JetStream log stream"),
        "unexpected propagated error: {error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn unconfigured_append_rejects_missing_stream_without_creating_it() -> Result<()> {
    require_nextest();

    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client);
    let session_id = "unconfigured-append-missing";
    let stream_name = stream_name_for_session(session_id);
    let log = NatsSessionLog::new(jetstream.clone(), session_id);

    let error = log
        .append_event_async(&SessionLogEntry::Cancel {
            fence_token: 1,
            cancellation_id: None,
            requested_by: None,
            timestamp: None,
        })
        .await
        .expect_err("an unconfigured handle must not create a missing stream");
    assert!(
        format!("{error:#}").contains("without a configured creation replica count"),
        "unexpected append policy error: {error:#}"
    );

    let error = match jetstream.get_stream(&stream_name).await {
        Ok(_) => panic!("unconfigured append created stream '{stream_name}'"),
        Err(error) => error,
    };
    match error.kind() {
        async_nats::jetstream::context::GetStreamErrorKind::JetStream(error) => assert_eq!(
            error.kind(),
            async_nats::jetstream::ErrorCode::STREAM_NOT_FOUND
        ),
        kind => panic!("expected STREAM_NOT_FOUND after rejected append, got {kind:?}"),
    }
    Ok(())
}

/// Only an explicit missing-message response is a retention gap. A broker
/// failure must not produce a successful, truncated transcript.
#[tokio::test]
async fn nats_session_log_rejects_transport_errors_instead_of_skipping_entries() -> Result<()> {
    use futures_util::StreamExt;
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let js = async_nats::jetstream::new(client.clone());
    let log = NatsSessionLog::new_with_replicas(js.clone(), "read-failure", 1);
    log.append_event_async(&SessionLogEntry::Cancel {
        fence_token: 1,
        cancellation_id: None,
        requested_by: None,
        timestamp: None,
    })
    .await?;
    let info = client
        .request(
            format!(
                "$JS.API.STREAM.INFO.{}",
                stream_name_for_session("read-failure")
            ),
            "{}".into(),
        )
        .await?
        .payload;
    let mut requests = client.subscribe("FAULT.>".to_string()).await?;
    client.flush().await?;
    let responder = tokio::spawn(async move {
        while let Some(request) = requests.next().await {
            let payload = if asks_for_metadata_bucket(request.subject.as_str()) {
                stream_not_found()
            } else if request.subject.as_str().contains(".MSG.GET.") {
                serde_json::to_vec(&json!({"error": {"code": 503, "err_code": 10008, "description": "injected storage failure"}})).unwrap().into()
            } else {
                info.clone()
            };
            client
                .publish(request.reply.unwrap(), payload)
                .await
                .unwrap();
        }
    });
    let faulty = NatsSessionLog::new(
        async_nats::jetstream::with_prefix(async_nats::connect(server.url()).await?, "FAULT"),
        "read-failure",
    );
    let result = faulty.load_events_async().await;
    responder.abort();
    let error = result.expect_err("a failed read must not silently omit the entry");
    let message = format!("{error:#}");
    assert!(message.contains("stream sequence 1"), "{message}");
    assert!(message.contains("injected storage failure"), "{message}");
    Ok(())
}

#[tokio::test]
async fn nats_session_log_still_skips_confirmed_retention_gaps() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
    let log = NatsSessionLog::new_with_replicas(js.clone(), "read-gap", 1);
    for fence_token in 1..=3 {
        log.append_event_async(&SessionLogEntry::Cancel {
            fence_token,
            cancellation_id: None,
            requested_by: None,
            timestamp: None,
        })
        .await?;
    }
    js.get_stream(stream_name_for_session("read-gap"))
        .await?
        .delete_message(2)
        .await?;
    let entries = log.load_events_async().await?;
    assert_eq!(
        entries.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        vec![1, 3]
    );
    Ok(())
}

#[tokio::test]
async fn nats_session_log_round_trips_and_reconstructs() -> Result<()> {
    require_nextest();

    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };

    let config = Config {
        nats_servers: vec![harnx_runtime::config::NatsServerConfig {
            user_id: None,
            name: "local".to_string(),
            url: server.url().to_string(),
            token: None,
            user: None,
            password: None,
            replicas: None,
            tls: None,
            tls_cert: None,
            tls_key: None,
            tls_ca: None,
            ignore_discovered_servers: None,
            agents: vec![],
        }],
        ..Default::default()
    };
    let jetstream = config.nats_jetstream("local").await?;
    let log = NatsSessionLog::new_with_replicas(jetstream.clone(), "session-roundtrip", 1);

    let entries = mixed_entries();
    let expected_yaml: Vec<String> = entries.iter().map(entry_yaml).collect::<Result<_>>()?;
    let mut seqs = Vec::new();
    for entry in &entries {
        seqs.push(log.append_event_async(entry).await?);
    }

    let loaded = log.load_events_async().await?;
    let loaded_entries: Vec<SessionLogEntry> =
        loaded.iter().map(|(_, entry)| entry.clone()).collect();
    let loaded_yaml: Vec<String> = loaded_entries
        .iter()
        .map(entry_yaml)
        .collect::<Result<_>>()?;
    assert_eq!(loaded_yaml, expected_yaml);
    assert_eq!(seqs, loaded.iter().map(|(seq, _)| *seq).collect::<Vec<_>>());

    let replayed = log.replay_from_async(loaded[1].0).await?;
    let replayed_yaml: Vec<String> = replayed.iter().map(entry_yaml).collect::<Result<_>>()?;
    assert_eq!(replayed_yaml, expected_yaml[2..].to_vec());

    let state = reconstruct_state(&loaded_entries);
    assert_eq!(state.turn_status, TurnStatus::Idle);
    assert!(state.next_turn_messages.is_empty());
    assert!(state.resumable_ctx.is_none());

    Ok(())
}

#[tokio::test]
async fn nats_session_log_orphan_repair_matches_file_replay() -> Result<()> {
    require_nextest();

    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };

    let config = Config {
        nats_servers: vec![harnx_runtime::config::NatsServerConfig {
            user_id: None,
            name: "local".to_string(),
            url: server.url().to_string(),
            token: None,
            user: None,
            password: None,
            replicas: None,
            tls: None,
            tls_cert: None,
            tls_key: None,
            tls_ca: None,
            ignore_discovered_servers: None,
            agents: vec![],
        }],
        ..Default::default()
    };
    let jetstream = config.nats_jetstream("local").await?;
    let log = NatsSessionLog::new_with_replicas(jetstream.clone(), "session-orphan", 1);

    let entries = orphan_entries();
    let expected_yaml: Vec<String> = entries.iter().map(entry_yaml).collect::<Result<_>>()?;
    for entry in &entries {
        log.append_event_async(entry).await?;
    }

    let loaded = log.load_events_async().await?;
    let loaded_entries: Vec<SessionLogEntry> =
        loaded.iter().map(|(_, entry)| entry.clone()).collect();
    let loaded_yaml: Vec<String> = loaded_entries
        .iter()
        .map(entry_yaml)
        .collect::<Result<_>>()?;
    assert_eq!(loaded_yaml, expected_yaml);

    let state = reconstruct_state(&loaded_entries);
    assert!(matches!(
        state.turn_status,
        TurnStatus::InFlightResumable { .. }
    ));
    let resumable = state.resumable_ctx.expect("resumable ctx");
    assert_eq!(resumable.pending_tool_results.len(), 0);
    assert_eq!(resumable.fence_token, Some(77));

    let repaired =
        harnx_runtime::nats_session_log::load_session_from_entries(&loaded, "nats-session")?;
    let tail = repaired.messages.last().expect("tail message");
    assert_eq!(tail.role, MessageRole::Tool);
    // Orphan repair synthesizes a "lost" ToolResults for the un-answered tool
    // call. The marker lives in the tool result's `output` JSON (same as the
    // file-log path), not in the message's rendered text.
    let MessageContent::ToolCalls(tc) = &tail.content else {
        panic!("expected ToolCalls content on repaired tail message");
    };
    assert_eq!(tc.tool_results.len(), 1);
    let output_str = tc.tool_results[0].output.to_string();
    assert!(
        output_str.contains("tool response lost"),
        "expected synthesized lost-response error, got: {output_str}"
    );

    Ok(())
}

fn entry_yaml(entry: &SessionLogEntry) -> Result<String> {
    harnx_runtime::nats_session_log::serialize_entry(entry)
}

fn mixed_entries() -> Vec<SessionLogEntry> {
    vec![
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("hello".to_string()),
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::ToolCalls {
            text: "running bash".to_string(),
            thought: Some("need directory list".to_string()),
            calls: vec![ToolCall::new(
                "Bash".to_string(),
                json!({"command": "ls"}),
                Some("call-1".to_string()),
                None,
            )],
            timestamp: None,
            fence_token: Some(41),
        },
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                user_surfaces: Vec::new(),
                id: Some("call-1".to_string()),
                name: "Bash".to_string(),
                output: json!({"stdout": "Cargo.toml"}),
                markdown: None,
                content: vec![],
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        },
        SessionLogEntry::Cancel {
            fence_token: 41,
            cancellation_id: None,
            requested_by: None,
            timestamp: None,
        },
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text("done".to_string()),
            timestamp: None,
            fence_token: None,
        },
    ]
}

fn orphan_entries() -> Vec<SessionLogEntry> {
    vec![
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("run tool".to_string()),
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::ToolCalls {
            text: "working".to_string(),
            thought: Some("thinking".to_string()),
            calls: vec![ToolCall::new(
                "Bash".to_string(),
                json!({"command": "pwd"}),
                Some("call-orphan".to_string()),
                None,
            )],
            timestamp: None,
            fence_token: Some(77),
        },
    ]
}
