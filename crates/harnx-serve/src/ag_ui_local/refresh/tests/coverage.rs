//! Branch coverage for local lag recovery and subscription preflight.
use super::*;
use crate::transcript_snapshot::HistorySnapshot;
use serde_json::Value;

/// Drain the response body to EOF and parse every SSE data frame.
async fn frames(response: crate::AppResponse) -> Vec<Value> {
    let bytes = tokio::time::timeout(Duration::from_secs(30), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|json| serde_json::from_str(json).unwrap())
        .collect()
}

/// Ack every chunk like the HTTP delivery owner and return all bytes.
async fn drain(mut stream: sse_output::OutputStream) -> String {
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(chunk) = stream.next().await {
            if let Ok(chunk) = chunk {
                bytes.extend_from_slice(&chunk.bytes);
                if let Some(ack) = chunk.accepted {
                    let _ = ack.send(());
                }
            }
        }
    })
    .await
    .expect("the output must end");
    String::from_utf8(bytes).unwrap()
}

fn user_message(id: &str, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.into()),
        role: MessageRole::User,
        content: harnx_core::message::MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

fn watched_prompt_error(fixture: &Fixture, message: &str) -> impl std::future::Future<Output = ()> {
    let log = fixture.log.clone();
    let message = message.to_owned();
    async move {
        log.append_event_async(&SessionLogEntry::Error {
            message,
            fence_token: 1,
            timestamp: None,
        })
        .await
        .unwrap();
    }
}

/// Run production `build` with a lagged receiver. The fake actor answers the
/// lag `Observe` with `after` as state and `read` as the fresh observer, then
/// publishes one more live event and closes the broadcast.
async fn lag_flow(
    fixture: &Fixture,
    previous: Arc<LocalObserver>,
    read: Arc<LocalObserver>,
    state: SessionState,
) -> Vec<Value> {
    let broadcast = LocalEventSender::channel(64);
    let first = subscription(previous, broadcast.subscribe(), SessionState::Pending);
    assert_eq!(
        first.observer.as_ref().unwrap().pending_prompt_seq,
        Some(1),
        "subscription must pin the watched prompt"
    );
    let _ = fixture;
    let (tx, mut commands) = tokio::sync::mpsc::channel(1);
    let (stream, guard) =
        crate::ag_ui_local::build(SessionHandle { tx, actor_id: 1 }, first, run())
            .await
            .unwrap();
    // Overflow the production-size receiver while initial HTTP output is stalled.
    for index in 0..256 {
        broadcast.output(LocalEvent::Event(crate::ag_ui_sync::history_warning_event(
            format!("queued-{index}"),
        )));
    }
    let actor = tokio::spawn(async move {
        // The consumer keeps its original receiver, which still holds the
        // queued backlog when the follow-up event is published, so it can lag
        // again. Answer every `Observe` the same way until the output ends.
        let mut broadcast = Some(broadcast);
        while let Some(SessionCommand::Observe { reply }) = commands.recv().await {
            let events = match &broadcast {
                Some(broadcast) => broadcast.subscribe(),
                None => LocalEventSender::channel(1).subscribe(),
            };
            reply
                .send(subscription(read.clone(), events, state.clone()))
                .unwrap_or_else(|_| panic!("lag observer disconnected"));
            if let Some(broadcast) = broadcast.take() {
                broadcast.output(LocalEvent::Event(crate::ag_ui_sync::history_warning_event(
                    "after-lag-continues".into(),
                )));
                // Dropping the last sender ends the stream after the event above.
            }
        }
    });
    let stream = crate::serve_shutdown::close_output_on_shutdown(
        stream,
        guard,
        Default::default(),
        "lag-thread",
        "lag-run",
    );
    let events = frames(sse_output::response(stream, "lag-thread", ()).unwrap()).await;
    tokio::time::timeout(Duration::from_secs(30), actor)
        .await
        .unwrap()
        .unwrap();
    events
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_lag_with_active_session_replaces_and_keeps_following() {
    let fixture = Fixture::new().await;
    let previous = fixture.read().await;
    fixture
        .log
        .append_event_async(&user_message("later", "appended while lagged"))
        .await
        .unwrap();
    let read = fixture.read().await;
    assert!(read.replay.cut().retained_tail() > previous.replay.cut().retained_tail());
    let events = lag_flow(&fixture, previous, read, SessionState::Pending).await;
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["name"].as_str().or(event["type"].as_str()).unwrap())
        .collect();
    let snapshot = kinds
        .iter()
        .position(|kind| *kind == "MESSAGES_SNAPSHOT")
        .expect("lag recovery emits the replacement snapshot");
    assert!(events[snapshot]
        .to_string()
        .contains("appended while lagged"));
    let after = events
        .iter()
        .position(|event| event.to_string().contains("after-lag-continues"))
        .expect("Next::Continue must keep consuming live events after the replacement");
    assert!(snapshot < after, "{kinds:?}");
    assert!(
        !kinds.contains(&"RUN_FINISHED") && !kinds.contains(&"RUN_ERROR"),
        "active session must not terminate on lag: {kinds:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_lag_settled_session_reports_pinned_prompt_error_from_watched_seq() {
    let fixture = Fixture::new().await;
    let previous = fixture.read().await;
    watched_prompt_error(&fixture, "provider exploded after lag").await;
    let read = fixture.read().await;
    // `run().watched_message` is None, so watched_error must fall back to the
    // prompt sequence pinned from the subscription's observer.
    let events = lag_flow(&fixture, previous, read, SessionState::Idle).await;
    let terminals: Vec<_> = events
        .iter()
        .filter(|event| matches!(event["type"].as_str(), Some("RUN_FINISHED" | "RUN_ERROR")))
        .collect();
    assert_eq!(terminals.len(), 1, "{events:?}");
    assert_eq!(terminals[0]["type"], "RUN_ERROR");
    assert_eq!(terminals[0]["message"], "provider exploded after lag");
    assert_eq!(terminals[0]["runId"], "lag-run");
    assert_eq!(events.last(), Some(terminals[0]));
    assert!(
        !events
            .iter()
            .any(|event| event.to_string().contains("after-lag-continues")),
        "Next::Done must stop before later live events"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_finish_without_watched_prompt_emits_plain_run_finished() {
    let fixture = Fixture::new().await;
    let previous = fixture.read().await;
    watched_prompt_error(&fixture, "error for a prompt nobody watches").await;
    let stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let output = output(writer, previous);
        assert_eq!(output.watched_seq, None);
        output.finish(&SessionState::Idle).await
    });
    let text = drain(stream).await;
    assert!(text.contains("RUN_FINISHED"), "{text}");
    assert!(!text.contains("RUN_ERROR"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_watched_seq_fallback_selects_that_prompts_terminal_error() {
    let fixture = Fixture::new().await;
    watched_prompt_error(&fixture, "first prompt failed").await;
    let second = fixture
        .log
        .append_event_async(&user_message("second", "second prompt"))
        .await
        .unwrap();
    let previous = fixture.read().await;

    // The unanswered second prompt has no terminal; the earlier error must
    // not leak into it.
    let unanswered = previous.clone();
    let stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let mut output = output(writer, unanswered);
        output.watched_seq = Some(second);
        output.finish(&SessionState::Idle).await
    });
    let text = drain(stream).await;
    assert!(text.contains("RUN_FINISHED"), "{text}");
    assert!(!text.contains("first prompt failed"), "{text}");

    let stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let mut output = output(writer, previous);
        output.watched_seq = Some(1);
        output.finish(&SessionState::Idle).await
    });
    let text = drain(stream).await;
    assert!(text.contains("RUN_ERROR"), "{text}");
    assert!(text.contains("first prompt failed"), "{text}");
    assert!(!text.contains("RUN_FINISHED"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_lag_without_observer_but_pinned_previous_fails_without_advancing() {
    let fixture = Fixture::new().await;
    let previous = fixture.read().await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let mut output = output(writer, previous.clone());
        let old_seq = output.delivered_seq;
        let mut legacy = subscription(
            previous.clone(),
            LocalEventSender::channel(8).subscribe(),
            SessionState::Idle,
        );
        legacy.observer = None;
        legacy.snapshot = HistorySnapshot::from_entries(
            &[(1, user_message("legacy", "must not be replayed"))],
            &harnx_core::session::Session::default(),
            false,
        )
        .unwrap();
        let result = output.replace_after_lag(&mut legacy).await;
        tx.send((
            result.map_err(|error| error.to_string()),
            output.delivered_seq == old_seq,
            Arc::ptr_eq(output.previous.as_ref().unwrap(), &previous),
        ))
        .unwrap();
        Ok(())
    });
    let text = drain(stream).await;
    let (result, delivered_unchanged, previous_kept) = rx.await.unwrap();
    assert_eq!(
        result.unwrap_err(),
        "Pinned observer unavailable during lag recovery"
    );
    assert!(delivered_unchanged && previous_kept);
    assert!(
        !text.contains("MESSAGES_SNAPSHOT") && !text.contains("must not be replayed"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_lag_without_observer_or_previous_replays_legacy_snapshot() {
    let fixture = Fixture::new().await;
    let seed = fixture.read().await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let mut output = output(writer, seed.clone());
        output.previous = None;
        let mut legacy = subscription(
            seed,
            LocalEventSender::channel(8).subscribe(),
            SessionState::Idle,
        );
        legacy.observer = None;
        legacy.snapshot = HistorySnapshot::from_entries(
            &[(1, user_message("legacy", "legacy lag message"))],
            &harnx_core::session::Session::default(),
            false,
        )
        .unwrap();
        tx.send(output.replace_after_lag(&mut legacy).await.is_ok())
            .unwrap();
        assert!(
            legacy.snapshot.messages.is_empty(),
            "snapshot is consumed exactly once"
        );
        Ok(())
    });
    let text = drain(stream).await;
    assert!(rx.await.unwrap());
    assert!(text.contains("MESSAGES_SNAPSHOT"), "{text}");
    assert!(text.contains("legacy lag message"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_build_rejects_subscription_observer_error_before_response() {
    let fixture = Fixture::new().await;
    let mut failed = subscription(
        fixture.read().await,
        LocalEventSender::channel(8).subscribe(),
        SessionState::Idle,
    );
    failed.observer_error = Some("observer attach failed".into());
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    match crate::ag_ui_local::build(SessionHandle { tx, actor_id: 1 }, failed, run()).await {
        Err(crate::ag_ui::AgUiError::Internal(message)) => {
            assert_eq!(message, "observer attach failed")
        }
        Err(other) => panic!("wrong error variant: {other:?}"),
        Ok(_) => panic!("observer_error must fail before any response is built"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_build_rejects_recreated_stream_before_response() {
    let fixture = Fixture::legacy().await;
    let stale = subscription(
        fixture.read().await,
        LocalEventSender::channel(8).subscribe(),
        SessionState::Idle,
    );
    let js = fixture
        .config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .unwrap();
    js.delete_stream(harnx_runtime::nats_session_log::stream_name_for_session(
        &fixture.key.storage_key(),
    ))
    .await
    .unwrap();
    fixture
        .log
        .append_event_async(&user_message("recreated", "different incarnation"))
        .await
        .unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    match crate::ag_ui_local::build(SessionHandle { tx, actor_id: 1 }, stale, run()).await {
        Err(crate::ag_ui::AgUiError::Internal(message)) => {
            assert!(message.contains("incarnation"), "{message}")
        }
        Err(other) => panic!("wrong error variant: {other:?}"),
        Ok(_) => panic!("recreated stream must fail preflight before any response is built"),
    }
}
