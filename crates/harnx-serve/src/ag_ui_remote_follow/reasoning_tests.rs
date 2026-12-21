use super::*;
use crate::{ag_ui_lifecycle::LiveStreamGuard, transcript_snapshot::HistorySnapshot};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::Session,
};
use harnx_runtime::nats_event_sink::LiveEventState;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio_stream::StreamExt;

const THOUGHT: &str = "check the durable reply";
const ANSWER: &str = "done";

#[tokio::test]
async fn queued_remote_snapshot_and_reasoning_share_one_fenced_batch() {
    let [snapshot] = HistorySnapshot::from_entries(&reply_history(), &Session::default(), false)
        .unwrap()
        .live_events();
    for opted_in in [false, true] {
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        // The older snapshot and its reasoning must both be dropped.
        for after_seq in [1, 2] {
            tx.try_send(QueuedEvent {
                after_seq,
                event: snapshot.clone(),
            })
            .unwrap();
        }
        drop(tx);
        let frames = event_frames_with_guard(
            rx,
            LiveEventState::default(),
            2,
            Arc::new(Mutex::new(LiveStreamGuard::default())),
            features(opted_in),
        )
        .collect::<Vec<_>>()
        .await;
        assert_eq!(frames.len(), 1, "snapshot and companion must share a batch");
        assert_reasoning_frames(&decode_frames(&frames), opted_in);
    }
}

#[tokio::test]
async fn queued_remote_snapshot_and_both_companions_share_one_fenced_batch() {
    let [snapshot] = HistorySnapshot::from_entries(&reply_history(), &Session::default(), false)
        .unwrap()
        .live_events();
    for (features, names) in [
        (
            SnapshotFeatures::WITH_TOOL_COALESCE,
            &["history_tool_coalesce"][..],
        ),
        (
            SnapshotFeatures::ALL,
            &["history_reasoning", "history_tool_coalesce"][..],
        ),
    ] {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.try_send(QueuedEvent {
            after_seq: 1,
            event: snapshot.clone(),
        })
        .unwrap();
        drop(tx);
        let frames = event_frames_with_guard(
            rx,
            LiveEventState::default(),
            1,
            Arc::new(Mutex::new(LiveStreamGuard::default())),
            features,
        )
        .collect::<Vec<_>>()
        .await;
        assert_eq!(
            frames.len(),
            1,
            "snapshot and companions must share a batch"
        );
        let events = decode_frames(&frames);
        let at = events
            .iter()
            .position(|e| e["type"] == "MESSAGES_SNAPSHOT")
            .unwrap();
        assert!(events[at].get("rawEvent").is_none());
        let companions: Vec<_> = events[at + 1..]
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(companions, names);
        // A snapshot without keyed calls still replaces the map with `{}`.
        assert_eq!(events.last().unwrap()["value"], json!({}));
    }
}

#[tokio::test]
async fn remote_attach_completed_before_follow_hydrates_opted_in_reasoning() {
    let history = reply_history();
    for opted_in in [false, true] {
        let stream = complete_remote_attach(
            RemoteEventStreamParams {
                session_id: "remote-reasoning",
                run_id: "run",
                thread_id: "thread",
                snapshot_frame: None,
                session_base: Some(Session::default()),
                features: features(opted_in),
            },
            RemoteFollowTerminal::Finished,
            &history,
            [Bytes::new(), Bytes::new()],
        )
        .unwrap();
        let events = decode_frames(&stream.collect::<Vec<_>>().await);
        assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
        assert_reasoning_frames(&events, opted_in);
    }
}

fn features(opted_in: bool) -> SnapshotFeatures {
    if opted_in {
        SnapshotFeatures::WITH_HISTORY_REASONING
    } else {
        SnapshotFeatures::default()
    }
}

fn reply_history() -> Vec<(u64, SessionLogEntry)> {
    vec![(
        2,
        SessionLogEntry::Message {
            id: Some("remote-assistant".into()),
            role: MessageRole::Assistant,
            content: MessageContent::Text(format!("<think>\n{THOUGHT}\n</think>\n{ANSWER}")),
            timestamp: None,
            fence_token: None,
        },
    )]
}

fn decode_frames(frames: &[Bytes]) -> Vec<Value> {
    frames
        .iter()
        .flat_map(|frame| std::str::from_utf8(frame).unwrap().lines())
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|json| serde_json::from_str(json).unwrap())
        .collect()
}

fn assert_reasoning_frames(events: &[Value], opted_in: bool) {
    let snapshots = events
        .iter()
        .filter(|e| e["type"] == "MESSAGES_SNAPSHOT")
        .count();
    assert_eq!(snapshots, 1);
    let snapshot_at = events
        .iter()
        .position(|e| e["type"] == "MESSAGES_SNAPSHOT")
        .unwrap();
    let snapshot = &events[snapshot_at];
    assert!(
        snapshot.get("rawEvent").is_none(),
        "internal reasoning must never be sent in rawEvent"
    );
    let [row] = snapshot["messages"].as_array().unwrap().as_slice() else {
        panic!("expected one row in snapshot: {snapshot}");
    };
    assert_eq!(row["role"], "assistant");
    assert_eq!(row["content"], ANSWER);
    let companions = events
        .iter()
        .filter(|e| e["name"] == "history_reasoning")
        .count();
    assert_eq!(companions, usize::from(opted_in));
    if opted_in {
        let id = row["id"].as_str().unwrap();
        assert_eq!(
            events[snapshot_at + 1],
            json!({
                "type": "CUSTOM", "name": "history_reasoning", "value": { (id): [THOUGHT] },
            })
        );
    }
}

#[tokio::test]
async fn runtime_notes_queued_remote_units_are_fenced_whole_and_never_interleave() {
    use crate::transcript_snapshot::tests::runtime_units::{
        assert_closes, assert_unit, decode_chunks, open_guard,
    };
    let snapshot = HistorySnapshot::from_messages(&[harnx_core::message::Message::new(
        MessageRole::User,
        MessageContent::Text("private future note\n雪".into()),
    )
    .with_id("runtime-note-v1-queued")]);
    for accepted in [false, true] {
        let (tx, rx) = tokio::sync::mpsc::channel(3);
        for after_seq in [1, 2, 3] {
            let [event] = snapshot.clone().live_events();
            tx.try_send(QueuedEvent { after_seq, event }).unwrap();
        }
        drop(tx);
        let features = SnapshotFeatures::WITH_RUNTIME_NOTES;
        let frames = event_frames_with_guard(
            rx,
            LiveEventState::default(),
            if accepted { 2 } else { 4 },
            Arc::new(Mutex::new(open_guard())),
            features,
        )
        .collect::<Vec<_>>()
        .await;
        if accepted {
            assert_eq!(frames.len(), 2, "one encoded unit per admitted snapshot");
            let first = decode_chunks(&frames[0]);
            assert_closes(&first);
            assert_unit(&first, &snapshot, features);
            assert_unit(&decode_chunks(&frames[1]), &snapshot, features);
        } else {
            let events = decode_frames(&frames);
            assert_eq!(
                events.len(),
                5,
                "only final lifecycle closes; no rejected prelude/compaction/map"
            );
            assert!(events.iter().all(|event| event["type"] != "CUSTOM"));
        }
    }
}
