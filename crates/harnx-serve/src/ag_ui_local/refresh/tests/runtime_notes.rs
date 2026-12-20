use super::*;
use crate::transcript_snapshot::{
    tests::{
        keyed_tool_entries,
        runtime_units::{assert_closes, assert_unit, decode_chunks, open_guard},
    },
    HistorySnapshot, SessionCompaction,
};

#[tokio::test]
async fn runtime_notes_lag_without_observer_or_previous_preserves_ordered_companions() {
    let mut entries = keyed_tool_entries();
    entries.push((
        6,
        SessionLogEntry::Message {
            id: Some("runtime-note-v1-lag-fallback".into()),
            role: MessageRole::User,
            content: harnx_core::message::MessageContent::Text("literal future note\n雪".into()),
            timestamp: None,
            fence_token: None,
        },
    ));
    let mut snapshot =
        HistorySnapshot::from_entries(&entries, &harnx_core::session::Session::default(), false)
            .unwrap();
    let compaction = SessionCompaction {
        message_id: crate::ag_ui_sync::wire_message_id("compaction:7").to_string(),
        compaction_seq: 7,
        summary: "earlier history".into(),
        from_seq: 1,
        to_seq: 2,
        kept_count: None,
        earlier_compaction: None,
    };
    snapshot.messages.insert(0, compaction.message());
    snapshot.compaction = Some(compaction);
    assert!(!snapshot.reasoning.is_empty());
    assert!(!snapshot.tool_coalesce.is_empty());
    assert!(!snapshot.runtime_notes.is_empty());
    assert_runtime_note_lag_fallback(snapshot).await;
}

#[tokio::test]
async fn runtime_notes_lag_without_observer_or_previous_emits_empty_replacement() {
    assert_runtime_note_lag_fallback(HistorySnapshot::default()).await;
}

async fn assert_runtime_note_lag_fallback(snapshot: HistorySnapshot) {
    for history_reasoning in [false, true] {
        for tool_coalesce in [false, true] {
            let features = SnapshotFeatures {
                history_reasoning,
                tool_coalesce,
                ..SnapshotFeatures::WITH_RUNTIME_NOTES
            };
            let replacement = snapshot.clone();
            let guard = Arc::new(Mutex::new(open_guard()));
            let delivery_guard = guard.clone();
            let (checked, check) = tokio::sync::oneshot::channel();
            let stream = sse_output::produce(
                OutputBudget {
                    chunk_bytes: 7,
                    queue_slots: 2,
                },
                move |writer| async move {
                    let (tx, _rx) = tokio::sync::mpsc::channel(1);
                    let mut output = LocalOutput {
                        handle: SessionHandle { tx, actor_id: 1 },
                        writer,
                        run: LocalRun { features, ..run() },
                        previous: None,
                        delivered_seq: 9,
                        watched_seq: None,
                        state: FirstRunState::Active,
                        projected_guard: open_guard(),
                        delivery_guard,
                    };
                    let mut read = SubscribeResult {
                        observer_error: None,
                        snapshot: replacement,
                        history_warnings: vec![],
                        state: SessionState::Idle,
                        events: LocalEventSender::channel(8).subscribe(),
                        observer: None,
                        log_entries: None,
                        tokens_usage: None,
                        session_base: None,
                    };
                    output.replace_after_lag(&mut read).await?;
                    assert_eq!(read.snapshot, HistorySnapshot::default());
                    assert!(output.previous.is_none());
                    assert_eq!(output.delivered_seq, 9);
                    let projected_closed =
                        output.projected_guard.finalize_open_lifecycles().is_empty();
                    output.writer.delivered().await?;
                    checked.send(projected_closed).unwrap();
                    Ok(())
                },
            );
            // Use the HTTP delivery owner, not a helper that only serializes events.
            let stream = crate::serve_shutdown::close_output_on_shutdown(
                stream,
                guard.clone(),
                Default::default(),
                "lag-thread",
                "lag-run",
            );
            let response = sse_output::response(stream, "lag-thread", ()).unwrap();
            let bytes =
                tokio::time::timeout(Duration::from_secs(10), response.into_body().collect())
                    .await
                    .unwrap()
                    .unwrap()
                    .to_bytes();
            let events = decode_chunks(&bytes);
            assert_closes(&events);
            assert_unit(&events, &snapshot, features);
            assert!(check.await.unwrap(), "projected lifecycles must reset");
            assert!(
                guard.lock().unwrap().finalize_open_lifecycles().is_empty(),
                "delivered replacement must reset delivery lifecycles"
            );
        }
    }
}
