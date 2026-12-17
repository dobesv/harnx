use super::*;
use crate::{
    ag_ui_events::frame_guarded_live_event,
    ag_ui_lifecycle::LiveStreamGuard,
    serve_shutdown::{close_output_on_shutdown, ServeShutdown, StreamDrainConfig},
};
use harnx_core::message::MessageRole;
use serde_json::json;
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

fn fast_shutdown() -> ServeShutdown {
    ServeShutdown::new(
        StreamDrainConfig::new(Duration::from_millis(1), Duration::from_millis(1)).unwrap(),
    )
}

fn shutdown_response<G: Send + Sync + 'static>(
    output: OutputStream,
    guard: SharedLiveStreamGuard,
    shutdown: ServeShutdown,
    drop_guard: G,
) -> crate::AppResponse {
    let stream = close_output_on_shutdown(output, guard, shutdown, "thread", "run");
    sse_output::response(stream, "thread", drop_guard).unwrap()
}

async fn read_until_snapshot_started(
    response: &mut crate::AppResponse,
    parser: &mut SnapshotParser,
) -> Result<()> {
    while !parser
        .pending
        .windows(b"MESSAGES_SNAPSHOT".len())
        .any(|part| part == b"MESSAGES_SNAPSHOT")
    {
        let frame = response
            .body_mut()
            .frame()
            .await
            .context("stream ended before MESSAGES_SNAPSHOT started")??;
        parser.push(&frame.into_data().unwrap());
    }
    assert!(
        parser
            .events
            .iter()
            .all(|event| event["type"] != "MESSAGES_SNAPSHOT"),
        "expected mid-event pause before MESSAGES_SNAPSHOT completed"
    );
    Ok(())
}

async fn assert_deadline_abort(
    response: &mut crate::AppResponse,
    parser: &SnapshotParser,
) -> Result<()> {
    let error = tokio::time::timeout(Duration::from_secs(1), response.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(response.body_mut().frame().await.is_none());
    assert!(parser
        .events
        .iter()
        .all(|event| event["name"] != "history_reasoning"
            && event["type"] != "RUN_ERROR"
            && event["type"] != "RUN_FINISHED"));
    assert!(!parser
        .pending
        .windows(b"RUN_ERROR".len())
        .any(|part| part == b"RUN_ERROR"));
    assert!(!parser.pending.ends_with(b"\n\n"));
    Ok(())
}

fn open_guard_lifecycles() -> Result<SharedLiveStreamGuard> {
    let guard = Arc::new(Mutex::new(LiveStreamGuard::default()));
    let id = uuid::Uuid::new_v4().to_string();
    for start in [
        json!({"type":"TEXT_MESSAGE_START","messageId":id,"role":"assistant"}),
        json!({"type":"STEP_STARTED","stepName":"step"}),
        json!({"type":"TOOL_CALL_START","toolCallId":"tool","toolCallName":"read"}),
        json!({"type":"THINKING_START"}),
        json!({"type":"THINKING_TEXT_MESSAGE_START"}),
    ] {
        let event = serde_json::from_value(start)?;
        assert!(frame_guarded_live_event(event, &mut guard.lock().unwrap()).is_some());
    }
    Ok(guard)
}

fn event_names(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| {
            event["name"]
                .as_str()
                .or_else(|| event["type"].as_str())
                .unwrap()
        })
        .collect()
}

struct DropSignal(Option<oneshot::Sender<()>>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// Shut down mid-snapshot: the snapshot and every negotiated companion
/// complete before the reconnect error.
async fn assert_shutdown_completes_snapshot_unit(
    features: SnapshotFeatures,
    companions: &[&str],
) -> Result<()> {
    let entries = vec![message(
        Some("thought"),
        MessageRole::Assistant,
        &format!(
            "<think>\nreason \"雪\" 🦀\n</think>\n{}",
            "answer ".repeat(40)
        ),
    )];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let guard = open_guard_lifecycles()?;
    let shutdown = fast_shutdown();
    let output = source.stream(
        features,
        Some(guard.clone()),
        OutputBudget {
            chunk_bytes: 11,
            queue_slots: 1,
        },
    );
    let mut response = shutdown_response(output, guard.clone(), shutdown.clone(), ());
    let mut parser = SnapshotParser::default();
    read_until_snapshot_started(&mut response, &mut parser).await?;

    shutdown.begin(Duration::from_secs(5));
    while let Some(frame) = response.body_mut().frame().await {
        parser.push(&frame?.into_data().unwrap());
    }
    assert!(parser.pending.is_empty());
    let mut expected = vec![
        "session_compaction",
        "TEXT_MESSAGE_END",
        "STEP_FINISHED",
        "TOOL_CALL_END",
        "THINKING_TEXT_MESSAGE_END",
        "THINKING_END",
        "MESSAGES_SNAPSHOT",
    ];
    expected.extend_from_slice(companions);
    expected.push("RUN_ERROR");
    assert_eq!(event_names(&parser.events), expected);
    assert_eq!(
        parser.events.last().unwrap()["message"],
        "Server is shutting down; reconnect to continue the run."
    );
    assert!(guard.lock().unwrap().finalize_open_lifecycles().is_empty());

    let mut actual_snapshot = parser.events[6..7 + companions.len()].to_vec();
    let mut expected_snapshot: Vec<Value> =
        HistorySnapshot::from_entries(&raw(&entries), &Default::default(), false)?
            .events_for(features)
            .into_iter()
            .skip(1)
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
    normalize_ids(&mut actual_snapshot);
    normalize_ids(&mut expected_snapshot);
    assert_eq!(actual_snapshot, expected_snapshot);
    Ok(())
}

#[tokio::test]
async fn shutdown_mid_snapshot_completes_messages_and_reasoning_before_reconnect_error(
) -> Result<()> {
    assert_shutdown_completes_snapshot_unit(
        SnapshotFeatures::WITH_HISTORY_REASONING,
        &["history_reasoning"],
    )
    .await
}

#[tokio::test]
async fn shutdown_mid_snapshot_completes_every_companion_before_reconnect_error() -> Result<()> {
    assert_shutdown_completes_snapshot_unit(
        SnapshotFeatures::ALL,
        &["history_reasoning", "history_tool_coalesce"],
    )
    .await
}

#[tokio::test]
async fn shutdown_at_safe_boundary_before_first_poll_emits_lifecycle_closes_once() -> Result<()> {
    let entries = vec![message(
        Some("thought"),
        MessageRole::Assistant,
        "<think>\nreason\n</think>\nvisible",
    )];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let guard = open_guard_lifecycles()?;
    let shutdown = fast_shutdown();
    let mut output = source.stream(
        SnapshotFeatures::WITH_HISTORY_REASONING,
        Some(guard.clone()),
        OutputBudget {
            chunk_bytes: 64,
            queue_slots: 64,
        },
    );
    // Stage through the explicit barrier, but don't acknowledge delivery. This
    // deterministically parks the source before the first HTTP body poll.
    let mut queued = Vec::new();
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(1), output.next())
            .await?
            .context("source ended before delivery barrier")??;
        let barrier = chunk.accepted.is_some();
        queued.push(Ok(chunk));
        if barrier {
            break;
        }
    }
    let output = Box::pin(futures_util::stream::iter(queued).chain(output));
    let mut response = shutdown_response(output, guard.clone(), shutdown.clone(), ());

    shutdown.begin(Duration::from_secs(5));
    let mut parser = SnapshotParser::default();
    while let Some(frame) = response.body_mut().frame().await {
        parser.push(&frame?.into_data().unwrap());
    }
    assert!(parser.pending.is_empty());
    assert_eq!(
        event_names(&parser.events),
        [
            "TEXT_MESSAGE_END",
            "STEP_FINISHED",
            "TOOL_CALL_END",
            "THINKING_TEXT_MESSAGE_END",
            "THINKING_END",
            "RUN_ERROR",
        ]
    );
    assert_eq!(
        parser.events.last().unwrap()["message"],
        "Server is shutting down; reconnect to continue the run."
    );
    assert!(guard.lock().unwrap().finalize_open_lifecycles().is_empty());
    Ok(())
}

#[tokio::test]
async fn shutdown_deadline_mid_event_and_between_snapshot_and_reasoning_abort_without_injected_json(
) -> Result<()> {
    let entries = vec![message(
        Some("thought"),
        MessageRole::Assistant,
        &format!(
            "<think>\n{}\n</think>\n{}",
            "reason ".repeat(40),
            "x".repeat(5_000)
        ),
    )];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let budget = OutputBudget {
        chunk_bytes: 7,
        queue_slots: 1,
    };

    let shutdown = fast_shutdown();
    let mut response = shutdown_response(
        source.stream(SnapshotFeatures::WITH_HISTORY_REASONING, None, budget),
        Arc::new(Mutex::new(LiveStreamGuard::default())),
        shutdown.clone(),
        (),
    );
    let mut parser = SnapshotParser::default();
    read_until_snapshot_started(&mut response, &mut parser).await?;
    assert!(!parser.pending.ends_with(b"\n\n"));
    shutdown.begin(Duration::ZERO);
    assert_deadline_abort(&mut response, &parser).await?;
    assert!(parser
        .events
        .iter()
        .all(|event| event["type"] != "MESSAGES_SNAPSHOT"));

    let shutdown = fast_shutdown();
    let mut response = shutdown_response(
        source.stream(SnapshotFeatures::WITH_HISTORY_REASONING, None, budget),
        Arc::new(Mutex::new(LiveStreamGuard::default())),
        shutdown.clone(),
        (),
    );
    let mut parser = SnapshotParser::default();
    while !parser
        .events
        .iter()
        .any(|event| event["type"] == "MESSAGES_SNAPSHOT")
    {
        let frame = response
            .body_mut()
            .frame()
            .await
            .context("stream ended before MESSAGES_SNAPSHOT completed")??;
        parser.push(&frame.into_data().unwrap());
    }
    shutdown.begin(Duration::ZERO);
    assert_deadline_abort(&mut response, &parser).await
}

#[tokio::test]
async fn shutdown_abort_and_disconnect_release_snapshot_producer_and_guard() -> Result<()> {
    let entries = vec![message(
        Some("large"),
        MessageRole::Assistant,
        &format!("<think>\nreason\n</think>\n{}", "x".repeat(5_000)),
    )];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let budget = OutputBudget {
        chunk_bytes: 7,
        queue_slots: 1,
    };

    let shutdown = fast_shutdown();
    let (producer_tx, producer_rx) = oneshot::channel();
    let (guard_tx, guard_rx) = oneshot::channel();
    let abort_source = source.clone();
    let output = sse_output::produce(budget, move |writer| async move {
        let _producer = DropSignal(Some(producer_tx));
        abort_source
            .write(&writer, SnapshotFeatures::WITH_HISTORY_REASONING, None)
            .await
            .map_err(io::Error::other)
    });
    let mut response = shutdown_response(
        output,
        Arc::new(Mutex::new(LiveStreamGuard::default())),
        shutdown.clone(),
        DropSignal(Some(guard_tx)),
    );
    let mut parser = SnapshotParser::default();
    read_until_snapshot_started(&mut response, &mut parser).await?;
    shutdown.begin(Duration::ZERO);
    let error = tokio::time::timeout(Duration::from_secs(1), response.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    tokio::time::timeout(Duration::from_secs(1), producer_rx)
        .await
        .unwrap()
        .unwrap();
    drop(response);
    tokio::time::timeout(Duration::from_secs(1), guard_rx)
        .await
        .unwrap()
        .unwrap();

    let (producer_tx, producer_rx) = oneshot::channel();
    let (guard_tx, guard_rx) = oneshot::channel();
    let output = sse_output::produce(budget, move |writer| async move {
        let _producer = DropSignal(Some(producer_tx));
        source
            .write(&writer, SnapshotFeatures::WITH_HISTORY_REASONING, None)
            .await
            .map_err(io::Error::other)
    });
    let mut response = shutdown_response(
        output,
        Arc::new(Mutex::new(LiveStreamGuard::default())),
        fast_shutdown(),
        DropSignal(Some(guard_tx)),
    );
    let mut parser = SnapshotParser::default();
    read_until_snapshot_started(&mut response, &mut parser).await?;
    drop(response);
    tokio::time::timeout(Duration::from_secs(1), producer_rx)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), guard_rx)
        .await
        .unwrap()
        .unwrap();
    Ok(())
}

#[tokio::test]
async fn shutdown_after_reasoning_delivers_owed_attachment_and_control_sidecars() -> Result<()> {
    let entries = vec![
        entry(
            json!({"type":"message","id":"image","role":"user","content":[{"type":"image_url","image_url":{"url":"cid:media:image"}}]}),
        ),
        entry(
            json!({"type":"handoff_committed","target_agent":"agent","target_session_id":"session","handoff_tool_call_id":"handoff"}),
        ),
    ];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let features = SnapshotFeatures::WITH_HISTORY_REASONING;
    let output = source.hydration_stream(
        features,
        None,
        None,
        OutputBudget {
            chunk_bytes: 7,
            queue_slots: 1,
        },
    );
    let shutdown = fast_shutdown();
    let mut response = shutdown_response(
        output,
        Arc::new(Mutex::new(LiveStreamGuard::default())),
        shutdown.clone(),
        (),
    );
    let mut parser = SnapshotParser::default();
    while !parser
        .events
        .iter()
        .any(|event| event["name"] == "history_reasoning")
    {
        parser.push(
            &response
                .body_mut()
                .frame()
                .await
                .context("missing reasoning")??
                .into_data()
                .unwrap(),
        );
    }
    shutdown.begin(Duration::from_secs(5));
    while let Some(frame) = response.body_mut().frame().await {
        parser.push(&frame?.into_data().unwrap());
    }
    assert!(parser.pending.is_empty());
    assert_eq!(
        event_names(&parser.events),
        [
            "session_compaction",
            "MESSAGES_SNAPSHOT",
            "history_reasoning",
            "message_attachments",
            "session_handoff",
            "RUN_ERROR"
        ]
    );
    let mut actual = parser.events[..5].to_vec();
    let mut expected = reference(&raw(&entries), features, false)?;
    normalize_ids(&mut actual);
    normalize_ids(&mut expected);
    assert_eq!(actual, expected);
    Ok(())
}
