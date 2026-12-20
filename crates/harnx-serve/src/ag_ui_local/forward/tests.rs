use super::*;
use crate::{
    ag_ui_events::FirstRunState,
    ag_ui_lifecycle::LiveStreamGuard,
    ag_ui_local::LocalRun,
    local_events::AdvisoryStamp,
    session_actor_types::SessionHandle,
    sse_output::{self, OutputBudget},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[tokio::test]
async fn rejected_local_advisories_restore_first_run_state_and_projected_guard() {
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let guard = Arc::new(Mutex::new(LiveStreamGuard::default()));
    let delivery_guard = guard.clone();
    let (checked, check) = tokio::sync::oneshot::channel();
    let stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let mut output = stream::LocalOutput {
            handle: SessionHandle { tx, actor_id: 1 },
            writer,
            run: LocalRun {
                prompted: true,
                watched_message: None,
                features: Default::default(),
                run_id: "run".into(),
                thread_id: "thread".into(),
            },
            previous: None,
            delivered_seq: 9,
            watched_seq: None,
            state: FirstRunState::AwaitingStarted,
            projected_guard: LiveStreamGuard::default(),
            delivery_guard,
        };
        let stale = || {
            Some(AdvisoryStamp {
                after_seq: 8,
                live: Default::default(),
            })
        };
        output.forward(serde_json::from_value(json!({"type":"TEXT_MESSAGE_START", "messageId":"00000000-0000-0000-0000-000000000000", "role":"assistant"})).unwrap(), stale()).await?;
        let guard_restored = output.projected_guard.finalize_open_lifecycles().is_empty();
        output
            .forward(
                serde_json::from_value(
                    json!({"type":"RUN_ERROR", "message":"rejected stale error"}),
                )
                .unwrap(),
                stale(),
            )
            .await?;
        let state_restored = matches!(output.state, FirstRunState::AwaitingStarted);
        checked.send((guard_restored, state_restored)).unwrap();
        output.forward(serde_json::from_value(json!({"type":"TEXT_MESSAGE_CONTENT", "messageId":"00000000-0000-0000-0000-000000000000", "delta":"admitted content"})).unwrap(), Some(AdvisoryStamp { after_seq: 9, live: Default::default() })).await?;
        output.forward(serde_json::from_value(json!({"type":"RUN_FINISHED", "threadId":uuid::Uuid::nil(), "runId":uuid::Uuid::nil()})).unwrap(), None).await?;
        Ok(())
    });
    let stream = crate::serve_shutdown::close_output_on_shutdown(
        stream,
        guard,
        Default::default(),
        "thread",
        "run",
    );
    let response = sse_output::response(stream, "thread", ()).unwrap();
    let bytes = tokio::time::timeout(Duration::from_secs(10), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    assert_eq!(
        check.await.unwrap(),
        (true, true),
        "both rejected-event mutations must roll back"
    );
    let events: Vec<Value> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "RUN_FINISHED"
        ]
    );
    assert_eq!(events[1]["delta"], "admitted content");
    assert!(!String::from_utf8_lossy(&bytes).contains("rejected stale error"));
}

#[tokio::test]
async fn runtime_notes_local_admission_drops_entire_prelude_and_guarded_unit_is_atomic() {
    use crate::transcript_snapshot::{
        tests::runtime_units::{assert_closes, assert_unit, decode_chunks, open_guard},
        HistorySnapshot, SnapshotFeatures,
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let guard = Arc::new(Mutex::new(open_guard()));
    let delivery_guard = guard.clone();
    let features = SnapshotFeatures::WITH_RUNTIME_NOTES;
    let snapshot = HistorySnapshot::from_messages(&[harnx_core::message::Message::new(
        harnx_core::message::MessageRole::User,
        harnx_core::message::MessageContent::Text("literal future note\n雪".into()),
    )
    .with_id("runtime-note-v1-local")]);
    let expected = snapshot.clone();
    let output = sse_output::produce(
        OutputBudget {
            chunk_bytes: 7,
            queue_slots: 2,
        },
        move |writer| async move {
            let mut output = stream::LocalOutput {
                handle: SessionHandle { tx, actor_id: 1 },
                writer,
                run: LocalRun {
                    prompted: true,
                    watched_message: None,
                    features,
                    run_id: "run".into(),
                    thread_id: "thread".into(),
                },
                previous: None,
                delivered_seq: 9,
                watched_seq: None,
                state: FirstRunState::Active,
                projected_guard: open_guard(),
                delivery_guard,
            };
            let [event] = snapshot.clone().live_events();
            output
                .forward(
                    event,
                    Some(AdvisoryStamp {
                        after_seq: 8,
                        live: Default::default(),
                    }),
                )
                .await?;
            let [event] = snapshot.live_events();
            output
                .forward(
                    event,
                    Some(AdvisoryStamp {
                        after_seq: 9,
                        live: Default::default(),
                    }),
                )
                .await?;
            output.writer.delivered().await?;
            Ok(())
        },
    );
    let output = crate::serve_shutdown::close_output_on_shutdown(
        output,
        guard.clone(),
        Default::default(),
        "thread",
        "run",
    );
    let response = sse_output::response(output, "thread", ()).unwrap();
    let bytes = tokio::time::timeout(Duration::from_secs(10), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    let events = decode_chunks(&bytes);
    assert_closes(&events);
    assert_unit(&events, &expected, features);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["name"] == "history_snapshot_start")
            .count(),
        1
    );
    assert!(guard.lock().unwrap().finalize_open_lifecycles().is_empty());
}
