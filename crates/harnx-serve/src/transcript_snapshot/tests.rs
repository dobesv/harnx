pub(crate) mod runtime_units;
mod stable_ids;

use super::*;
use crate::history_projection::HistoryToolCoalesce;
use crate::session_actor::{SessionCapabilities, SessionInfo, SessionState};

const FIRST_SUMMARY: &str =
    "The session log stores tool calls and results separately. No messages were kept.";
const LATEST_SUMMARY: &str = "Earlier log inspection is archived. The latest prompt, verification round and final reply remain verbatim.";

pub(crate) fn fixture(through: u64) -> Vec<(u64, SessionLogEntry)> {
    let entries: Vec<(u64, SessionLogEntry)> = serde_json::from_str(include_str!(
        "../../../harnx-core/tests/fixtures/compaction-history.json"
    ))
    .expect("shared compaction fixture");
    entries
        .into_iter()
        .filter(|(seq, _)| *seq <= through)
        .collect()
}

fn snapshot(through: u64) -> HistorySnapshot {
    HistorySnapshot::from_entries(&fixture(through), &Session::default(), false).unwrap()
}

fn message_rows(snapshot: &HistorySnapshot) -> Vec<Value> {
    snapshot
        .messages
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .collect()
}

fn info(snapshot: HistorySnapshot) -> SessionInfo {
    SessionInfo {
        state: SessionState::Idle,
        worker_active: false,
        history_snapshot: snapshot.messages,
        history_reasoning: snapshot.reasoning,
        history_tool_coalesce: snapshot.tool_coalesce,
        history_runtime_notes: snapshot.runtime_notes,
        compaction: snapshot.compaction,
        history_warnings: Vec::new(),
        capabilities: SessionCapabilities {
            can_prompt: true,
            can_cancel: false,
            supports_snapshot: true,
        },
        last_turn: None,
        incarnation: None,
    }
}

#[test]
fn zero_kept_snapshot_contains_summary_instead_of_blank_history() {
    let snapshot = snapshot(6);
    assert_eq!(
        message_rows(&snapshot),
        vec![json!({
            "id": crate::ag_ui_sync::wire_message_id("compaction:5"),
            "role": "assistant", "content": FIRST_SUMMARY,
        })]
    );
    assert_eq!(snapshot.compaction.unwrap().kept_count, Some(0));
}

#[test]
fn prompt_tail_and_later_activity_follow_summary_once() {
    let snapshot = snapshot(23);
    let rows = message_rows(&snapshot);
    let roles: Vec<_> = rows
        .iter()
        .map(|row| row["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        [
            "assistant",
            "user",
            "assistant",
            "tool",
            "assistant",
            "user",
            "assistant"
        ]
    );
    assert_visible_text(&rows);
    assert_retained_tool_round(&rows);
}

fn assert_visible_text(rows: &[Value]) {
    let contents: Vec<_> = rows
        .iter()
        .filter(|row| row["role"] != "tool")
        .map(|row| row["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        contents,
        [
            LATEST_SUMMARY,
            "Implement the shared transcript view and verify paging.",
            "Check the transcript view tests.",
            "The shared view is implemented. Paging tests passed.",
            "Show the previous compaction's history.",
            "The earlier window contains the original prompt and both tool rounds.",
        ]
    );
}

fn assert_retained_tool_round(rows: &[Value]) {
    assert_eq!(rows[2]["toolCalls"][0]["id"], "retained-round");
    assert_eq!(rows[3]["toolCallId"], "retained-round");
    assert!(rows[3]["content"]
        .as_str()
        .unwrap()
        .contains("Transcript view tests passed."));
}

#[test]
fn synthetic_assistant_has_string_content_and_stable_uuid_linked_from_metadata() {
    for through in [6, 23] {
        let snapshot = snapshot(through);
        let metadata = snapshot.compaction.as_ref().unwrap();
        let row = &message_rows(&snapshot)[0];
        assert_eq!(row["role"], "assistant");
        assert_eq!(row["content"], metadata.summary);
        assert_eq!(row["id"], metadata.message_id);
    }
}

#[test]
fn compaction_uuid_uses_existing_wire_id_namespace() {
    let first = snapshot(23).compaction.unwrap();
    let second = snapshot(23).compaction.unwrap();
    assert_eq!(first.message_id, second.message_id);
    assert_eq!(
        first.message_id,
        crate::ag_ui_sync::wire_message_id("compaction:15").to_string()
    );
    assert!(uuid::Uuid::parse_str(&first.message_id).is_ok());
}

#[test]
fn session_get_omits_metadata_until_compacted() {
    let result = crate::ag_ui_rpc::session_get_result(&info(snapshot(3)), "nats");
    assert!(result.get("compaction").is_none());
    assert_eq!(result["history_snapshot"].as_array().unwrap().len(), 2);
}

#[test]
fn session_get_serializes_compaction_metadata_without_unknown_counts() {
    let result = crate::ag_ui_rpc::session_get_result(&info(snapshot(23)), "nats");
    assert_eq!(
        result["compaction"],
        json!({
            "message_id": crate::ag_ui_sync::wire_message_id("compaction:15"),
            "compaction_seq": 15, "summary": LATEST_SUMMARY,
            "from_seq": 6, "to_seq": 14, "earlier_compaction": 5,
        })
    );
    assert_eq!(
        result["history_snapshot"][0]["id"],
        result["compaction"]["message_id"]
    );
}

#[test]
fn live_snapshot_carries_same_metadata_and_messages_as_session_get() {
    for through in [3, 6, 23] {
        let snapshot = snapshot(through);
        let result = crate::ag_ui_rpc::session_get_result(&info(snapshot.clone()), "nats");
        let events = snapshot.events_for(SnapshotFeatures::WITH_HISTORY_REASONING);
        assert_eq!(
            serde_json::to_value(&events[0]).unwrap(),
            json!({
                "type": "CUSTOM", "name": "session_compaction", "value": { "compaction": result["compaction"] },
            })
        );
        assert_eq!(
            serde_json::to_value(&events[1]).unwrap(),
            json!({
                "type": "MESSAGES_SNAPSHOT", "messages": result["history_snapshot"],
            })
        );
    }
}

#[test]
fn initial_attach_frames_carry_metadata_before_snapshot() {
    let snapshot = snapshot(6);
    let frames = crate::ag_ui_attach::initial_attach_frame(
        snapshot.clone(),
        Vec::new(),
        true,
        SnapshotFeatures::WITH_HISTORY_REASONING,
    )
    .unwrap();
    let events: Vec<Value> = std::str::from_utf8(&frames)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        events,
        snapshot
            .events_for(SnapshotFeatures::WITH_HISTORY_REASONING)
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect::<Vec<_>>()
    );
}

#[test]
fn queued_snapshot_expands_reasoning_only_for_opted_in_clients() {
    let message = harnx_core::message::Message::new(
        harnx_core::message::MessageRole::Assistant,
        harnx_core::message::MessageContent::Text(
            "<think>\ninspect state\n</think>\nanswer".into(),
        ),
    )
    .with_id("with-thought");
    let snapshot = HistorySnapshot::from_messages(&[message]);
    for snapshot in [snapshot, HistorySnapshot::default()] {
        for features in [
            SnapshotFeatures::default(),
            SnapshotFeatures::WITH_HISTORY_REASONING,
        ] {
            let expected = snapshot.clone().events_for(features);
            let live = snapshot
                .clone()
                .live_events()
                .into_iter()
                .flat_map(|event| features.expand_live_event(event))
                .collect::<Vec<_>>();
            assert_eq!(live, expected);
        }
    }
}

#[test]
fn prompted_attach_still_omits_snapshot_and_metadata() {
    assert!(crate::ag_ui_attach::initial_attach_frame(
        snapshot(23),
        Vec::new(),
        false,
        SnapshotFeatures::WITH_HISTORY_REASONING
    )
    .is_none());
}

#[test]
fn completed_event_adds_optional_fields_and_then_matching_snapshot() {
    use harnx_core::event::SessionEvent;
    let snapshot = snapshot(6);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let sink = crate::ag_ui::AgUiSink::new(tx, ag_ui_core::types::ids::MessageId::random());
    sink.emit_compacting_completed(
        SessionEvent::CompactingCompleted {
            compaction_id: Some("keep-nothing".into()),
            outcome: harnx_core::session::CompactOutcome::Compacted,
        },
        Some(snapshot.clone()),
    );
    assert_eq!(
        serde_json::to_value(rx.try_recv().unwrap()).unwrap(),
        json!({
            "type": "CUSTOM", "name": "session_compacting_completed", "value": {
                "compaction_id": "keep-nothing", "outcome": { "status": "compacted" },
                "summary": FIRST_SUMMARY, "from_seq": 1, "to_seq": 4, "compaction_seq": 5,
            },
        })
    );
    let remaining: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(remaining, snapshot.live_events());
}

#[test]
fn invalid_log_fails_projection_instead_of_showing_archived_messages() {
    let mut entries = fixture(23);
    entries.swap(0, 1);
    assert!(HistorySnapshot::from_entries(&entries, &Session::default(), false).is_err());
}

#[test]
fn rewinding_before_compaction_removes_summary_and_metadata() {
    let mut entries = fixture(23);
    entries.push((24, SessionLogEntry::Rewind { after_seq: 2 }));
    let actual = HistorySnapshot::from_entries(&entries, &Session::default(), false).unwrap();
    assert_eq!(actual, snapshot(3));
}

#[test]
fn edited_replacements_keep_order_even_with_shared_mutation_sequences() {
    let mut entries = fixture(23);
    let replacements = ["replacement one", "replacement two"]
        .map(replacement_prompt)
        .to_vec();
    entries.push((
        24,
        SessionLogEntry::EditEntries {
            from: 21,
            to: 21,
            replacements,
        },
    ));
    let actual = HistorySnapshot::from_entries(&entries, &Session::default(), false).unwrap();
    let rows = message_rows(&actual);
    let contents: Vec<_> = rows[5..]
        .iter()
        .map(|row| row["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        contents,
        [
            "replacement one",
            "replacement two",
            "The earlier window contains the original prompt and both tool rounds."
        ]
    );
}

fn replacement_prompt(text: &str) -> String {
    let mut entry = fixture(21).pop().unwrap().1;
    let SessionLogEntry::Message { content, .. } = &mut entry else {
        panic!("fixture prompt")
    };
    *content = harnx_core::message::MessageContent::Text(text.into());
    serde_json::to_string(&entry).unwrap()
}

#[test]
fn compacted_snapshot_preserves_inflight_tool_calls_while_worker_is_active() {
    let entries = fixture(17);
    let active = HistorySnapshot::from_entries(&entries, &Session::default(), true).unwrap();
    let idle = HistorySnapshot::from_entries(&entries, &Session::default(), false).unwrap();
    assert_eq!((active.messages.len(), idle.messages.len()), (3, 4));
    assert_eq!(active.compaction, idle.compaction);
}

#[test]
fn empty_archive_metadata_preserves_reversed_bounds() {
    let entries = vec![(
        1,
        SessionLogEntry::Compress {
            prompt: "summary".into(),
        },
    )];
    let actual = HistorySnapshot::from_entries(&entries, &Session::default(), false).unwrap();
    let metadata = actual.compaction.unwrap();
    assert_eq!((metadata.from_seq, metadata.to_seq), (1, 0));
}

const FEATURE_SETS: [SnapshotFeatures; 4] = [
    SnapshotFeatures {
        history_reasoning: false,
        tool_coalesce: false,
        runtime_notes: false,
    },
    SnapshotFeatures::WITH_HISTORY_REASONING,
    SnapshotFeatures::WITH_TOOL_COALESCE,
    SnapshotFeatures::ALL,
];

fn log_entry(value: Value) -> SessionLogEntry {
    serde_json::from_value(value).unwrap()
}

/// Two waits keyed alike, an unkeyed read and a round whose call has no
/// stored ID (its projected AG-UI ID is synthesized from the message).
pub(crate) fn keyed_tool_entries() -> Vec<(u64, SessionLogEntry)> {
    [
        json!({"type":"message","id":"prompt","role":"user","content":"wait for the child"}),
        json!({"type":"tool_calls","text":"<think>\nchild is busy\n</think>\nwaiting","calls":[
            {"name":"metis_session_wait","arguments":{"session_id":"s","prompt_id":"p"},"id":"wait-1"},
            {"name":"read","arguments":{"path":"a"},"id":"read-1"}]}),
        json!({"type":"tool_results","results":[
            {"name":"metis_session_wait","id":"wait-1","output":"pending","coalesce_key":"key-a"},
            {"name":"read","id":"read-1","output":"text"}]}),
        json!({"type":"tool_calls","text":"","calls":[
            {"name":"metis_session_wait","arguments":{"session_id":"s","prompt_id":"p"}}]}),
        json!({"type":"tool_results","results":[
            {"name":"metis_session_wait","output":"done","coalesce_key":"key-a"}]}),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, value)| (index as u64 + 1, log_entry(value)))
    .collect()
}

fn tool_call_ids(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .filter_map(|row| row["toolCalls"].as_array())
        .flatten()
        .map(|call| call["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn snapshot_features_parse_each_token_independently() {
    let parse = |values: &[&str]| {
        let mut headers = http::HeaderMap::new();
        for value in values {
            headers.append("x-harnx-snapshot-features", value.parse().unwrap());
        }
        let features = SnapshotFeatures::from_headers(&headers);
        (features.history_reasoning, features.tool_coalesce)
    };
    assert_eq!(parse(&[]), (false, false));
    assert_eq!(parse(&["tool-coalesce"]), (false, true));
    assert_eq!(parse(&["history-reasoning"]), (true, false));
    assert_eq!(parse(&[" tool-coalesce , history-reasoning"]), (true, true));
    assert_eq!(parse(&["history-reasoning", "tool-coalesce"]), (true, true));
    assert_eq!(parse(&["tool-coalescing,coalesce"]), (false, false));
}

#[test]
fn history_tool_coalesce_is_keyed_by_projected_tool_call_ids() {
    let snapshot =
        HistorySnapshot::from_entries(&keyed_tool_entries(), &Session::default(), false).unwrap();
    let ids = tool_call_ids(&message_rows(&snapshot));
    assert_eq!(ids.len(), 3);
    assert_eq!(&ids[..2], ["wait-1", "read-1"]);
    assert!(ids[2].ends_with("-tool-0"), "synthesized ID: {}", ids[2]);
    let expected: HistoryToolCoalesce = [
        ("wait-1".to_owned(), "key-a".to_owned()),
        (ids[2].clone(), "key-a".to_owned()),
    ]
    .into();
    assert_eq!(snapshot.tool_coalesce, expected);

    let result = crate::ag_ui_rpc::session_get_result(&info(snapshot), "nats");
    assert_eq!(result["history_tool_coalesce"], json!(expected));
    assert_eq!(
        tool_call_ids(result["history_snapshot"].as_array().unwrap()),
        ids
    );
}

#[test]
fn history_tool_coalesce_omits_pending_calls_and_is_empty_without_keys() {
    // The second round has no result yet: no history key until it settles.
    let entries = keyed_tool_entries()[..4].to_vec();
    let active = HistorySnapshot::from_entries(&entries, &Session::default(), true).unwrap();
    assert_eq!(
        active.tool_coalesce,
        [("wait-1".to_owned(), "key-a".to_owned())].into()
    );
    let result = crate::ag_ui_rpc::session_get_result(&info(snapshot(23)), "nats");
    assert_eq!(result["history_tool_coalesce"], json!({}));
}

#[test]
fn companions_follow_snapshot_in_negotiated_order_and_match_live_expansion() {
    let keyed =
        HistorySnapshot::from_entries(&keyed_tool_entries(), &Session::default(), false).unwrap();
    for snapshot in [keyed, HistorySnapshot::default()] {
        for features in FEATURE_SETS {
            let expected = snapshot.clone().events_for(features);
            let names: Vec<_> = expected
                .iter()
                .map(|event| {
                    let value = serde_json::to_value(event).unwrap();
                    value["name"]
                        .as_str()
                        .or_else(|| value["type"].as_str())
                        .unwrap()
                        .to_owned()
                })
                .collect();
            let mut wanted = vec!["session_compaction", "MESSAGES_SNAPSHOT"];
            if features.history_reasoning {
                wanted.push("history_reasoning");
            }
            if features.tool_coalesce {
                wanted.push("history_tool_coalesce");
            }
            assert_eq!(names, wanted);
            if features.tool_coalesce {
                let Event::Custom(companion) = expected.last().unwrap() else {
                    panic!("companion is CUSTOM")
                };
                // An empty map still replaces the client's history layer.
                assert_eq!(companion.value, json!(snapshot.tool_coalesce));
            }
            let live = snapshot
                .clone()
                .live_events()
                .into_iter()
                .flat_map(|event| features.expand_live_event(event))
                .collect::<Vec<_>>();
            assert_eq!(live, expected);
        }
    }
}
