use super::*;
use crate::ag_ui_lifecycle::LiveStreamGuard;

pub(crate) fn open_guard() -> LiveStreamGuard {
    let mut guard = LiveStreamGuard::default();
    for value in [
        json!({"type":"TEXT_MESSAGE_START","messageId":uuid::Uuid::nil(),"role":"assistant"}),
        json!({"type":"STEP_STARTED","stepName":"pending"}),
        json!({"type":"TOOL_CALL_START","toolCallId":"pending-tool","toolCallName":"read"}),
        json!({"type":"THINKING_START"}),
        json!({"type":"THINKING_TEXT_MESSAGE_START"}),
    ] {
        assert!(guard
            .frame_event(serde_json::from_value(value).unwrap())
            .is_some());
    }
    guard
}

/// Exercise UTF-8 and SSE delimiters split across transport reads.
pub(crate) fn decode_chunks(bytes: &[u8]) -> Vec<Value> {
    let mut pending = Vec::new();
    let mut events = Vec::new();
    for chunk in bytes.chunks(7) {
        pending.extend_from_slice(chunk);
        while let Some(end) = pending.windows(2).position(|pair| pair == b"\n\n") {
            let frame: Vec<_> = pending.drain(..end + 2).collect();
            if let Some(json) = frame[..end].strip_prefix(b"data: ") {
                events.push(serde_json::from_slice(json).unwrap());
            }
        }
    }
    assert!(pending.is_empty());
    events
}

pub(crate) fn assert_unit(
    events: &[Value],
    snapshot: &HistorySnapshot,
    features: SnapshotFeatures,
) {
    let at = events
        .iter()
        .position(|event| event["name"] == HISTORY_SNAPSHOT_START)
        .unwrap();
    let mut names = vec!["session_compaction"];
    if features.history_reasoning {
        names.push(HISTORY_REASONING);
    }
    if features.tool_coalesce {
        names.push(HISTORY_TOOL_COALESCE);
    }
    names.push(HISTORY_RUNTIME_NOTES);
    assert_eq!(events[at]["value"], json!({"companions": names}));
    assert_eq!(
        events[at + 1],
        json!({"type":"MESSAGES_SNAPSHOT","messages":snapshot.messages})
    );
    assert_eq!(
        events[at + 2]["value"],
        json!({"compaction":snapshot.compaction})
    );
    assert_eq!(
        events[at + 2..]
            .iter()
            .map(|event| event["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        names
    );
    assert_eq!(
        events.last().unwrap()["value"],
        json!(snapshot.runtime_notes)
    );
    for event in events {
        assert!(event.get("rawEvent").is_none());
    }
    if features.history_reasoning {
        assert_eq!(events[at + 3]["value"], json!(snapshot.reasoning));
    }
    if features.tool_coalesce {
        assert_eq!(
            events[events.len() - 2]["value"],
            json!(snapshot.tool_coalesce)
        );
    }
}

pub(crate) fn assert_closes(events: &[Value]) {
    assert_eq!(
        events[..5]
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "TEXT_MESSAGE_END",
            "STEP_FINISHED",
            "TOOL_CALL_END",
            "THINKING_TEXT_MESSAGE_END",
            "THINKING_END",
        ]
    );
    assert_eq!(events[5]["name"], HISTORY_SNAPSHOT_START);
    assert_eq!(events[6]["type"], "MESSAGES_SNAPSHOT");
}

#[test]
fn runtime_notes_guarded_materialized_and_live_wire_units_keep_compaction_and_final_map() {
    let note = harnx_core::message::Message::new(
        harnx_core::message::MessageRole::User,
        harnx_core::message::MessageContent::Text(
            "[Runtime note] unknown 敏感\nfull payload".into(),
        ),
    )
    .with_id("runtime-note-v1-wire");
    let mut noted = HistorySnapshot::from_messages(&[note]);
    let keyed =
        HistorySnapshot::from_entries(&keyed_tool_entries(), &Session::default(), false).unwrap();
    noted.messages.extend(keyed.messages);
    noted.reasoning = keyed.reasoning;
    noted.tool_coalesce = keyed.tool_coalesce;
    assert_eq!(noted.runtime_notes.len(), 1);
    for snapshot in [HistorySnapshot::default(), snapshot(6), noted] {
        for reasoning in [false, true] {
            for coalesce in [false, true] {
                let features = SnapshotFeatures {
                    history_reasoning: reasoning,
                    tool_coalesce: coalesce,
                    runtime_notes: true,
                };
                let materialized = snapshot.clone().events_for(features);
                let live: Vec<_> = snapshot
                    .clone()
                    .live_events()
                    .into_iter()
                    .flat_map(|event| features.expand_live_event(event))
                    .collect();
                assert_eq!(materialized, live);
                assert_eq!(
                    live.len(),
                    1,
                    "one guarded admission, never a standalone prelude"
                );
                let mut guard = open_guard();
                let bytes = guard.frame_event(live.into_iter().next().unwrap()).unwrap();
                let events = decode_chunks(&bytes);
                assert_closes(&events);
                assert_unit(&events, &snapshot, features);
                assert!(guard.finalize_open_lifecycles().is_empty());
                let attach = crate::ag_ui_attach::initial_attach_frame(
                    snapshot.clone(),
                    vec![],
                    true,
                    features,
                )
                .unwrap();
                let attach = decode_chunks(&attach);
                assert_eq!(attach, events[5..]);
            }
        }
    }
}

#[test]
fn runtime_notes_header_is_independent_and_legacy_unadorned_snapshot_stays_unchanged() {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        "x-harnx-snapshot-features",
        "unknown, runtime-notes".parse().unwrap(),
    );
    let features = SnapshotFeatures::from_headers(&headers);
    assert!(features.runtime_notes && !features.history_reasoning && !features.tool_coalesce);
    let event = crate::ag_ui_attach::snapshot_event(vec![]);
    assert_eq!(
        SnapshotFeatures::ALL
            .expand_live_event(event.clone())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&event)
    );
    let expected = HistorySnapshot::default();
    let explicit = features.expand_live_event(event).next().unwrap();
    assert_unit(
        &decode_chunks(
            crate::ag_ui_events::frame_event(&explicit)
                .unwrap()
                .as_bytes(),
        ),
        &expected,
        features,
    );
}
