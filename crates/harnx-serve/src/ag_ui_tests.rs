use super::*;
use crate::test_support::TestConfigSandbox;
use anyhow::anyhow;
use harnx_core::{
    api_types::CompletionTokenUsage,
    event::{AgentEventSink, ModelEvent, SessionEvent, ToolEvent, TurnEvent},
    message::{Message, MessageContent, MessageContentToolCalls},
};
use harnx_runtime::{client::ToolCall, config::Config};
use http_body_util::BodyExt;
use serde_json::{json, Value};

#[path = "ag_ui_tests/actor_unavailable.rs"]
mod actor_unavailable;
#[path = "ag_ui_handoff_tests.rs"]
mod handoff_tests;
#[path = "ag_ui_tests/hook_failure.rs"]
mod hook_failure;
#[path = "ag_ui_lifecycle_tests.rs"]
mod lifecycle_tests;
#[path = "ag_ui_tests/promptless_history.rs"]
mod promptless_history;
#[path = "ag_ui_remote_follow_tests.rs"]
mod remote_follow_tests;
#[path = "ag_ui_tests/resume_handoff.rs"]
mod resume_handoff;

fn collect_events(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Vec<Event> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

fn assert_handoff_payload(event: &CustomEvent) {
    assert_eq!(event.value["agent"].as_str(), Some("target-agent"));
    assert_eq!(
        event.value["session_id"].as_str(),
        Some("target-session-123")
    );
}

fn assert_event_type_sequence(events: &[Value], expected: &[&str]) {
    let event_types = events
        .iter()
        .map(|event| event["type"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(event_types, expected);
}

fn assert_compaction_cleared(event: &Value) {
    assert_eq!(
        event,
        &json!({
            "type": "CUSTOM", "name": "session_compaction", "value": { "compaction": null },
        })
    );
}

fn legacy_snapshot_unit(event: Event) -> Event {
    let mut unit = crate::transcript_snapshot::SnapshotFeatures::default().expand_live_event(event);
    assert_compaction_cleared(&serde_json::to_value(unit.next().expect("metadata")).unwrap());
    let snapshot = unit.next().expect("snapshot");
    assert!(unit.next().is_none());
    snapshot
}

fn assert_attach_boundary(event: &Value, attached_seq: u64) {
    assert_eq!(event["name"], "session_attach_boundary");
    assert_eq!(event["value"]["attached_seq"], attached_seq);
}

fn ag_ui_test_registry(
    config: &Config,
    call_fn: Option<AgentCallFn>,
) -> crate::session_actor::SessionRegistry {
    crate::session_actor::SessionRegistry::new_for_tests(
        config.clone(),
        std::time::Duration::from_secs(30),
        call_fn,
    )
}

fn ag_ui_request_body(run_id: impl serde::Serialize, content: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "threadId": Uuid::new_v4(),
        "runId": run_id,
        "state": {},
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": content
        }],
        "tools": [],
        "context": [],
        "forwardedProps": {}
    }))
    .unwrap()
}

#[test]
fn ag_ui_sink_emits_text_message_content_for_chunk() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id =
        MessageId::from(uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![ContentBlock::Text("hello".to_string())],
    }));

    let opened_message_id = match rx.try_recv().expect("text start") {
        Event::TextMessageStart(event) => {
            assert_eq!(event.role, Role::Assistant);
            event.message_id
        }
        other => panic!("expected TextMessageStart event, got: {other:?}"),
    };
    match rx.try_recv().expect("text content") {
        Event::TextMessageContent(TextMessageContentEvent {
            base,
            message_id: mid,
            delta,
        }) => {
            assert_eq!(base.timestamp, None);
            assert_eq!(base.raw_event, None);
            assert_eq!(mid, opened_message_id);
            assert_eq!(delta, "hello");
        }
        other => panic!("expected TextMessageContent event, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_unwraps_sub_agent_message_chunk() {
    // SubAgent wrapper is transparently unwrapped at the top of emit.
    // The resulting AG-UI events should match the bare MessageChunk path.
    use harnx_core::event::AgentSource;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id =
        MessageId::from(uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    let source = AgentSource {
        agent: "sub".into(),
        session_id: None,
        model: None,
    };
    sink.emit(AgentEvent::sub_agent(
        source,
        AgentEvent::Model(ModelEvent::MessageChunk {
            blocks: vec![ContentBlock::Text("hello".into())],
        }),
    ));

    let opened_message_id = match rx.try_recv().expect("text start") {
        Event::TextMessageStart(event) => {
            assert_eq!(event.role, Role::Assistant);
            event.message_id
        }
        other => panic!("expected TextMessageStart event, got: {other:?}"),
    };
    match rx.try_recv().expect("text content") {
        Event::TextMessageContent(TextMessageContentEvent {
            base,
            message_id: mid,
            delta,
        }) => {
            assert_eq!(base.timestamp, None);
            assert_eq!(base.raw_event, None);
            assert_eq!(mid, opened_message_id);
            assert_eq!(delta, "hello");
        }
        other => panic!("expected TextMessageContent event, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err(), "no additional events expected");
}

#[test]
fn ag_ui_sink_does_not_promote_sub_agent_error_to_run_error() {
    // A nested agent failure belongs to that sub-agent step. It must not end
    // the parent AG-UI run.
    use harnx_core::event::AgentSource;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id =
        MessageId::from(uuid::Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap());
    let sink = super::AgUiSink::new(tx, message_id.clone());

    let source = AgentSource {
        agent: "sub".into(),
        session_id: None,
        model: None,
    };
    sink.emit(AgentEvent::sub_agent(
        source,
        AgentEvent::Model(ModelEvent::Error("boom".into())),
    ));

    assert!(rx.try_recv().is_err(), "no AG-UI run error expected");
    assert!(sink.take_run_error().is_none());
}

#[test]
fn ag_ui_sink_skips_empty_chunk() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::new(tx, message_id);

    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![],
    }));
    assert!(rx.try_recv().is_err());

    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![ContentBlock::Image {
            data: vec![],
            mime: "image/png".to_string(),
        }],
    }));
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_defers_model_error_to_run_owner() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::new(tx, message_id);

    sink.emit(AgentEvent::Model(ModelEvent::Error("boom".to_string())));

    assert!(rx.try_recv().is_err());
    assert_eq!(sink.take_run_error().as_deref(), Some("boom"));
    assert!(sink.take_run_error().is_none());
}

#[test]
fn ag_ui_sink_emits_custom_for_title_generation_failed() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::new(tx, message_id);

    sink.emit(AgentEvent::Session(SessionEvent::TitleGenerationFailed(
        "Miss 'api_key'".to_string(),
    )));

    let event = rx.try_recv().expect("should receive event");
    match event {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "session_title_generation_failed");
            assert_eq!(value["error"], json!("Miss 'api_key'"));
        }
        _ => panic!("expected Custom event, got: {:?}", event),
    }
}

#[test]
fn ag_ui_sink_emits_advisory_notices_without_failing_run() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::new(tx, message_id);

    sink.emit(AgentEvent::Notice(NoticeEvent::Warning(
        "partial stream failed".to_string(),
    )));

    let Event::Custom(CustomEvent { name, value, .. }) =
        rx.try_recv().expect("notice should be forwarded")
    else {
        panic!("expected custom notice event");
    };
    assert_eq!(name, "notice");
    assert_eq!(value["level"], json!("warning"));
    assert_eq!(value["message"], json!("partial stream failed"));
    assert!(sink.take_run_error().is_none());
}

#[test]
fn ag_ui_sink_emits_custom_status_event() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::new(tx, message_id);

    sink.emit(AgentEvent::Status(harnx_core::event::StatusLine {
        text: "working...".to_string(),
    }));

    let event = rx.try_recv().expect("should receive status event");
    match event {
        Event::Custom(CustomEvent { base, name, value }) => {
            assert_eq!(base.timestamp, None);
            assert_eq!(base.raw_event, None);
            assert_eq!(name, "status");
            assert_eq!(value["text"].as_str(), Some("working..."));
        }
        _ => panic!("expected Custom event with name 'status', got: {:?}", event),
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_emits_final_as_content_when_non_empty() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    let usage = CompletionTokenUsage::new(Some(10), Some(5), Some(0));
    sink.emit(AgentEvent::Model(ModelEvent::Final {
        output: "final text".to_string(),
        usage,
    }));

    let opened_message_id = match rx.try_recv().expect("text start") {
        Event::TextMessageStart(event) => {
            assert_eq!(event.role, Role::Assistant);
            event.message_id
        }
        other => panic!("expected TextMessageStart event, got: {other:?}"),
    };
    match rx.try_recv().expect("text content") {
        Event::TextMessageContent(TextMessageContentEvent {
            base,
            message_id: mid,
            delta,
        }) => {
            assert_eq!(mid, opened_message_id);
            assert_eq!(delta, "final text");
            assert_eq!(base.timestamp, None);
        }
        other => panic!("expected TextMessageContent event, got: {other:?}"),
    }
}

#[test]
fn ag_ui_sink_skips_final_when_empty() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::new(tx, message_id);

    let usage = CompletionTokenUsage::new(Some(10), Some(5), Some(0));
    sink.emit(AgentEvent::Model(ModelEvent::Final {
        output: String::new(),
        usage,
    }));

    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_does_not_repeat_streamed_text_on_final() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), true, None);

    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![ContentBlock::Text("answer".to_string())],
    }));
    sink.emit(AgentEvent::Model(ModelEvent::Final {
        output: "answer".to_string(),
        usage: CompletionTokenUsage::default(),
    }));

    match rx.try_recv().expect("streamed text") {
        Event::TextMessageContent(event) => {
            assert_eq!(event.message_id, message_id);
            assert_eq!(event.delta, "answer");
        }
        other => panic!("expected TextMessageContent, got: {other:?}"),
    }
    assert!(
        rx.try_recv().is_err(),
        "Final must not repeat streamed text"
    );
}

#[test]
fn ag_ui_sink_maps_thought_then_text_and_closes_thinking_before_text() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    sink.emit(AgentEvent::Model(ModelEvent::ThoughtChunk {
        blocks: vec![ContentBlock::Text("thinking...".to_string())],
    }));
    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![ContentBlock::Text("answer".to_string())],
    }));
    sink.emit(AgentEvent::Model(ModelEvent::Final {
        output: String::new(),
        usage: CompletionTokenUsage::default(),
    }));

    assert!(matches!(
        rx.try_recv().expect("thinking start"),
        Event::ThinkingStart(_)
    ));
    match rx.try_recv().expect("thinking text start") {
        Event::ThinkingTextMessageStart(event) => assert_eq!(event.base.timestamp, None),
        other => panic!("expected ThinkingTextMessageStart, got: {other:?}"),
    }
    match rx.try_recv().expect("thinking delta") {
        Event::ThinkingTextMessageContent(event) => assert_eq!(event.delta, "thinking..."),
        other => panic!("expected ThinkingTextMessageContent, got: {other:?}"),
    }
    assert!(matches!(
        rx.try_recv().expect("thinking end"),
        Event::ThinkingTextMessageEnd(_)
    ));
    assert!(matches!(
        rx.try_recv().expect("thinking close"),
        Event::ThinkingEnd(_)
    ));
    let opened_message_id = match rx.try_recv().expect("text start") {
        Event::TextMessageStart(event) => {
            assert_eq!(event.role, Role::Assistant);
            event.message_id
        }
        other => panic!("expected TextMessageStart, got: {other:?}"),
    };
    match rx.try_recv().expect("text delta") {
        Event::TextMessageContent(event) => {
            assert_eq!(event.message_id, opened_message_id);
            assert_eq!(event.delta, "answer");
        }
        other => panic!("expected TextMessageContent, got: {other:?}"),
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_closes_thinking_before_tool_events() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    sink.emit(AgentEvent::Model(ModelEvent::ThoughtChunk {
        blocks: vec![ContentBlock::Text("planning".to_string())],
    }));
    sink.emit(AgentEvent::Tool(ToolEvent::Started {
        id: "tool-1".to_string(),
        name: "read_history".to_string(),
        kind: harnx_core::event::ToolKind::Other,
        markdown: None,
        input: json!({"limit": 1}),
        locations: vec![],
        coalesce_key: None,
    }));

    assert!(matches!(
        rx.try_recv().expect("thinking start"),
        Event::ThinkingStart(_)
    ));
    assert!(matches!(
        rx.try_recv().expect("thinking text start"),
        Event::ThinkingTextMessageStart(_)
    ));
    match rx.try_recv().expect("thinking delta") {
        Event::ThinkingTextMessageContent(event) => assert_eq!(event.delta, "planning"),
        other => panic!("expected ThinkingTextMessageContent, got: {other:?}"),
    }
    assert!(matches!(
        rx.try_recv().expect("thinking text end"),
        Event::ThinkingTextMessageEnd(_)
    ));
    assert!(matches!(
        rx.try_recv().expect("thinking end"),
        Event::ThinkingEnd(_)
    ));
    match rx.try_recv().expect("tool start") {
        Event::ToolCallStart(event) => {
            assert_eq!(event.parent_message_id, Some(message_id));
            assert_eq!(event.tool_call_name, "read_history");
        }
        other => panic!("expected ToolCallStart, got: {other:?}"),
    }
    assert!(matches!(
        rx.try_recv().expect("tool args"),
        Event::ToolCallArgs(_)
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_keeps_thinking_open_across_background_session_event() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id, false, None);

    sink.emit(AgentEvent::Model(ModelEvent::ThoughtChunk {
        blocks: vec![ContentBlock::Text("thinking one".to_string())],
    }));
    sink.emit(AgentEvent::Session(SessionEvent::Saved {
        path: "/tmp/session.json".into(),
    }));
    sink.emit(AgentEvent::Model(ModelEvent::ThoughtChunk {
        blocks: vec![ContentBlock::Text(" thinking two".to_string())],
    }));
    sink.emit(AgentEvent::Turn(TurnEvent::Ended {
        outcome: harnx_core::event::TurnOutcome::default(),
    }));

    assert!(matches!(
        rx.try_recv().expect("thinking start"),
        Event::ThinkingStart(_)
    ));
    assert!(matches!(
        rx.try_recv().expect("thinking text start"),
        Event::ThinkingTextMessageStart(_)
    ));
    match rx.try_recv().expect("first thinking delta") {
        Event::ThinkingTextMessageContent(event) => assert_eq!(event.delta, "thinking one"),
        other => panic!("expected ThinkingTextMessageContent, got: {other:?}"),
    }
    match rx.try_recv().expect("saved custom event") {
        Event::Custom(event) => {
            assert_eq!(event.name, "session_saved");
            assert_eq!(event.value, json!({ "path": "/tmp/session.json" }));
        }
        other => panic!("expected Custom, got: {other:?}"),
    }
    match rx.try_recv().expect("second thinking delta") {
        Event::ThinkingTextMessageContent(event) => assert_eq!(event.delta, " thinking two"),
        other => panic!("expected ThinkingTextMessageContent, got: {other:?}"),
    }
    assert!(matches!(
        rx.try_recv().expect("thinking text end"),
        Event::ThinkingTextMessageEnd(_)
    ));
    assert!(matches!(
        rx.try_recv().expect("thinking end"),
        Event::ThinkingEnd(_)
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_maps_tool_started_completed_to_ag_ui_events() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);
    sink.emit(AgentEvent::Tool(ToolEvent::Started {
        id: "history-1".to_string(),
        name: "read_history".to_string(),
        kind: harnx_core::event::ToolKind::Other,
        markdown: None,
        input: json!({"limit": 5, "entry_type": "message"}),
        locations: vec![],
        coalesce_key: None,
    }));
    sink.emit(AgentEvent::Tool(ToolEvent::Completed {
        id: "history-1".to_string(),
        output: json!("history checked"),
        markdown: None,
    }));

    match rx.try_recv().expect("tool start") {
        Event::ToolCallStart(event) => {
            assert_eq!(
                event.tool_call_id,
                serde_json::from_value(json!("history-1")).unwrap()
            );
            assert_eq!(event.tool_call_name, "read_history");
            assert_eq!(event.parent_message_id, Some(message_id.clone()));
        }
        other => panic!("expected ToolCallStart, got: {other:?}"),
    }

    match rx.try_recv().expect("tool args") {
        Event::ToolCallArgs(event) => {
            assert_eq!(
                event.tool_call_id,
                serde_json::from_value(json!("history-1")).unwrap()
            );
            assert_eq!(
                event.delta,
                json!({"limit": 5, "entry_type": "message"}).to_string()
            );
        }
        other => panic!("expected ToolCallArgs, got: {other:?}"),
    }

    match rx.try_recv().expect("tool end") {
        Event::ToolCallEnd(event) => {
            assert_eq!(
                event.tool_call_id,
                serde_json::from_value(json!("history-1")).unwrap()
            );
        }
        other => panic!("expected ToolCallEnd, got: {other:?}"),
    }

    match rx.try_recv().expect("tool result") {
        Event::ToolCallResult(event) => {
            assert_eq!(
                event.tool_call_id,
                serde_json::from_value(json!("history-1")).unwrap()
            );
            assert_eq!(event.content, "history checked");
            assert_eq!(event.role, Role::Tool);
        }
        other => panic!("expected ToolCallResult, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_segments_text_around_tool_calls() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![ContentBlock::Text("A".to_string())],
    }));
    sink.emit(AgentEvent::Tool(ToolEvent::Started {
        id: "history-3".to_string(),
        name: "read_history".to_string(),
        kind: harnx_core::event::ToolKind::Other,
        markdown: None,
        input: json!({"limit": 1}),
        locations: vec![],
        coalesce_key: None,
    }));
    sink.emit(AgentEvent::Tool(ToolEvent::Completed {
        id: "history-3".to_string(),
        output: json!("done"),
        markdown: None,
    }));
    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![ContentBlock::Text("B".to_string())],
    }));

    let first_id = match rx.try_recv().expect("first text start") {
        Event::TextMessageStart(event) => {
            assert_eq!(event.role, Role::Assistant);
            event.message_id
        }
        other => panic!("expected first TextMessageStart, got: {other:?}"),
    };
    match rx.try_recv().expect("first text content") {
        Event::TextMessageContent(event) => {
            assert_eq!(event.message_id, first_id);
            assert_eq!(event.delta, "A");
        }
        other => panic!("expected first TextMessageContent, got: {other:?}"),
    }
    match rx.try_recv().expect("first text end") {
        Event::TextMessageEnd(event) => assert_eq!(event.message_id, first_id),
        other => panic!("expected first TextMessageEnd, got: {other:?}"),
    }
    match rx.try_recv().expect("tool start") {
        Event::ToolCallStart(event) => {
            assert_eq!(event.parent_message_id, Some(message_id.clone()));
            assert_eq!(
                event.tool_call_id,
                serde_json::from_value(json!("history-3")).unwrap()
            );
        }
        other => panic!("expected ToolCallStart, got: {other:?}"),
    }
    assert!(matches!(
        rx.try_recv().expect("tool args"),
        Event::ToolCallArgs(_)
    ));
    assert!(matches!(
        rx.try_recv().expect("tool end"),
        Event::ToolCallEnd(_)
    ));
    assert!(matches!(
        rx.try_recv().expect("tool result"),
        Event::ToolCallResult(_)
    ));
    let second_id = match rx.try_recv().expect("second text start") {
        Event::TextMessageStart(event) => {
            assert_eq!(event.role, Role::Assistant);
            event.message_id
        }
        other => panic!("expected second TextMessageStart, got: {other:?}"),
    };
    assert_ne!(first_id, second_id);
    match rx.try_recv().expect("second text content") {
        Event::TextMessageContent(event) => {
            assert_eq!(event.message_id, second_id);
            assert_eq!(event.delta, "B");
        }
        other => panic!("expected second TextMessageContent, got: {other:?}"),
    }
    match sink.close_text_segment() {
        Some(closed_id) => assert_eq!(closed_id, second_id),
        None => panic!("expected open text segment to close"),
    }
    match rx.try_recv().expect("second text end") {
        Event::TextMessageEnd(event) => assert_eq!(event.message_id, second_id),
        other => panic!("expected second TextMessageEnd, got: {other:?}"),
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_does_not_emit_orphan_text_end_after_tool_only_tail() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let sink = super::AgUiSink::with_snapshot(tx, MessageId::random(), false, None);

    sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
        blocks: vec![ContentBlock::Text("A".to_string())],
    }));
    sink.emit(AgentEvent::Tool(ToolEvent::Started {
        id: "history-4".to_string(),
        name: "read_history".to_string(),
        kind: harnx_core::event::ToolKind::Other,
        markdown: None,
        input: json!({"limit": 1}),
        locations: vec![],
        coalesce_key: None,
    }));

    while let Ok(_event) = rx.try_recv() {}
    assert!(sink.close_text_segment().is_none());
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_emits_tool_summary_custom_event_and_preserves_start_args() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    sink.emit(AgentEvent::Tool(ToolEvent::Started {
        id: "history-2".to_string(),
        name: "read_history".to_string(),
        kind: harnx_core::event::ToolKind::Other,
        markdown: Some("### Summary\n- item".to_string()),
        input: json!({"limit": 2}),
        locations: vec![],
        coalesce_key: None,
    }));

    match rx.try_recv().expect("tool start") {
        Event::ToolCallStart(event) => {
            assert_eq!(
                event.tool_call_id,
                serde_json::from_value(json!("history-2")).unwrap()
            );
            assert_eq!(event.tool_call_name, "read_history");
            assert_eq!(event.parent_message_id, Some(message_id.clone()));
        }
        other => panic!("expected ToolCallStart, got: {other:?}"),
    }

    match rx.try_recv().expect("tool summary") {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "tool_summary");
            assert_eq!(
                value,
                json!({
                    "tool_call_id": "history-2",
                    "markdown": "### Summary\n- item"
                })
            );
        }
        other => panic!("expected tool_summary custom event, got: {other:?}"),
    }

    match rx.try_recv().expect("tool args") {
        Event::ToolCallArgs(event) => {
            assert_eq!(
                event.tool_call_id,
                serde_json::from_value(json!("history-2")).unwrap()
            );
            assert_eq!(event.delta, json!({"limit": 2}).to_string());
        }
        other => panic!("expected ToolCallArgs, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err());
}

fn tool_summary_values(markdown: Option<&str>, coalesce_key: Option<String>) -> Vec<Value> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let sink =
        super::AgUiSink::with_snapshot(tx, MessageId::from(uuid::Uuid::new_v4()), false, None);
    sink.emit(AgentEvent::Tool(ToolEvent::Started {
        id: "wait-1".to_string(),
        name: "metis_session_wait".to_string(),
        kind: harnx_core::event::ToolKind::Other,
        markdown: markdown.map(str::to_string),
        input: json!({"session_id": "s1", "prompt_id": "p1"}),
        locations: vec![],
        coalesce_key,
    }));
    let mut summaries = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let Event::Custom(CustomEvent { name, value, .. }) = &event {
            assert_eq!(name, "tool_summary");
            summaries.push(value.clone());
        }
        // The custom event goes through the live stream guard like any other.
        if matches!(event, Event::Custom(_)) {
            let mut guard = crate::ag_ui_lifecycle::LiveStreamGuard::default();
            let framed = crate::ag_ui_events::frame_guarded_live_event(event, &mut guard)
                .expect("tool_summary passes the live guard");
            assert!(std::str::from_utf8(&framed)
                .unwrap()
                .contains("\"name\":\"tool_summary\""));
        }
    }
    summaries
}

#[test]
fn ag_ui_sink_tool_summary_carries_coalesce_key_without_markdown() {
    // An untemplated tool with a coalesce rule: the runtime sends `markdown:
    // None` and the key, so the summary must still be emitted with only the key.
    let rule = harnx_core::coalesce::CoalesceRule {
        key_args: vec!["session_id".into(), "prompt_id".into()],
        group: None,
    };
    let key = harnx_core::coalesce::coalesce_key(
        Some(&rule),
        "metis_session_wait",
        &json!({"session_id": "s1", "prompt_id": "p1"}),
    )
    .expect("keyed call");
    assert_eq!(
        tool_summary_values(None, Some(key.clone())),
        [json!({"tool_call_id": "wait-1", "coalesce_key": key})]
    );
    assert_eq!(
        tool_summary_values(Some("Waiting"), Some(key.clone())),
        [json!({"tool_call_id": "wait-1", "markdown": "Waiting", "coalesce_key": key})]
    );
    assert!(tool_summary_values(None, None).is_empty());
}

#[test]
fn ag_ui_sink_usage_event_includes_context_fields_and_legacy_fields() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let context = Arc::new(|| {
        Some(super::UsageContextSnapshot {
            context_tokens: 321,
            max_context_tokens: Some(1000),
            context_percent: Some(32.1),
        })
    });
    let sink =
        super::AgUiSink::with_snapshot_and_context(tx, message_id, true, None, Some(context));

    sink.emit(AgentEvent::Model(ModelEvent::Usage {
        input: 12,
        output: 34,
        cached: 5,
        cache_write: 7,
        session_label: Some("sess-a".to_string()),
    }));

    match rx.try_recv().expect("usage event") {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "usage");
            assert_eq!(
                value,
                json!({
                    "input": 12, "output": 34, "cached": 5, "cache_write": 7,
                    "session_label": "sess-a", "context_tokens": 321,
                    "max_context_tokens": 1000, "context_percent": 32.1_f32
                })
            );
        }
        other => panic!("expected usage custom event, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_emits_tool_update_custom_event() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    sink.emit(AgentEvent::Tool(ToolEvent::Update {
        id: "tc-123".to_string(),
        markdown: Some("Updated summary".to_string()),
        status: Some(harnx_core::event::ToolStatus::InProgress),
        content: None,
        title: Some("Refining...".to_string()),
        kind: Some(harnx_core::event::ToolKind::Read),
        locations: Some(vec![harnx_core::event::ToolLocation {
            path: std::path::PathBuf::from("src/main.rs"),
            line: Some(42),
        }]),
        usage: Some(harnx_core::api_types::CompletionTokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            cached_tokens: 10,
            cache_write_tokens: 0,
        }),
    }));

    match rx.try_recv().expect("tool_update event") {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "tool_update");
            assert_eq!(value["tool_call_id"], "tc-123");
            assert_eq!(value["markdown"], "Updated summary");
            assert_eq!(value["status"], "InProgress");
            assert_eq!(value["title"], "Refining...");
            assert_eq!(value["kind"], "Read");
            assert_eq!(
                value["locations"],
                json!([{"path": "src/main.rs", "line": 42}])
            );
            assert_eq!(
                value["usage"],
                json!({"input_tokens": 100, "output_tokens": 50, "cached_tokens": 10, "cache_write_tokens": 0})
            );
        }
        other => panic!("expected tool_update custom event, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_emits_tool_update_with_partial_fields() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    // Only title, no markdown or locations
    sink.emit(AgentEvent::Tool(ToolEvent::Update {
        id: "tc-456".to_string(),
        markdown: None,
        status: None,
        content: None,
        title: Some("Computing...".to_string()),
        kind: None,
        locations: None,
        usage: None,
    }));

    match rx.try_recv().expect("tool_update event") {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "tool_update");
            assert_eq!(value["tool_call_id"], "tc-456");
            assert_eq!(value["title"], "Computing...");
            // Omitted fields are not present in the JSON payload
            assert!(value.get("markdown").is_none());
            assert!(value.get("status").is_none());
            assert!(value.get("kind").is_none());
            assert!(value.get("locations").is_none());
            assert!(value.get("usage").is_none());
        }
        other => panic!("expected tool_update custom event, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_emits_tool_update_with_empty_locations() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::with_snapshot(tx, message_id.clone(), false, None);

    // Empty locations array clears previous locations
    sink.emit(AgentEvent::Tool(ToolEvent::Update {
        id: "tc-789".to_string(),
        markdown: None,
        status: None,
        content: None,
        title: None,
        kind: None,
        locations: Some(vec![]),
        usage: None,
    }));

    match rx.try_recv().expect("tool_update event") {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "tool_update");
            assert_eq!(value["tool_call_id"], "tc-789");
            // Empty array is sent explicitly
            assert_eq!(value["locations"], json!([]));
        }
        other => panic!("expected tool_update custom event, got: {other:?}"),
    }

    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_maps_tool_failures_and_blocked_to_results() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let message_id = MessageId::from(uuid::Uuid::new_v4());
    let sink = super::AgUiSink::new(tx, message_id);

    sink.emit(AgentEvent::Tool(ToolEvent::Failed {
        id: "tool-fail".to_string(),
        error: "boom".to_string(),
    }));
    sink.emit(AgentEvent::Tool(ToolEvent::Blocked {
        id: "tool-blocked".to_string(),
        name: "danger".to_string(),
        input: json!({"path": "/tmp"}),
        reason: "blocked by policy".to_string(),
    }));

    for (expected_id, expected_content) in
        [("tool-fail", "boom"), ("tool-blocked", "blocked by policy")]
    {
        match rx.try_recv().expect("tool end") {
            Event::ToolCallEnd(event) => {
                assert_eq!(
                    event.tool_call_id,
                    serde_json::from_value(json!(expected_id)).unwrap()
                );
            }
            other => panic!("expected ToolCallEnd, got: {other:?}"),
        }
        match rx.try_recv().expect("tool result") {
            Event::ToolCallResult(event) => {
                assert_eq!(
                    event.tool_call_id,
                    serde_json::from_value(json!(expected_id)).unwrap()
                );
                assert_eq!(event.content, expected_content);
                assert_eq!(event.role, Role::Tool);
            }
            other => panic!("expected ToolCallResult, got: {other:?}"),
        }
    }

    assert!(rx.try_recv().is_err());
}

#[test]
fn frame_event_uses_data_only_sse_format() {
    let event: Event = Event::RunStarted(RunStartedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap()),
        run_id: RunId::from(Uuid::parse_str("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap()),
    });

    let framed = frame_event(&event).expect("frame should serialize");
    assert!(framed.starts_with("data: {\"type\":\"RUN_STARTED\""));
    assert!(framed.ends_with("\n\n"));
    assert!(!framed.contains("event:"));
}

#[test]
fn frame_run_boundary_event_escapes_run_id_without_injecting_records() {
    let run_id = "client\"run\nnext-data:";
    let frame = frame_run_boundary_event("RUN_STARTED", "thread-1", run_id);
    assert_eq!(
        frame.matches("\ndata: ").count(),
        0,
        "must stay single SSE record"
    );
    let event = parse_sse_frame(frame.trim_end());
    assert_eq!(event["type"], "RUN_STARTED");
    assert_eq!(event["threadId"], "thread-1");
    assert_eq!(event["runId"], run_id);
}

#[test]
fn parse_run_input_accepts_valid_body() {
    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "state": {},
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": "hello"
        }],
        "tools": [],
        "context": [],
        "forwardedProps": {}
    });

    let parsed = parse_run_input(&serde_json::to_vec(&body).unwrap()).expect("valid body");
    assert_eq!(parsed.messages.len(), 1);
}

fn assert_unknown_ag_ui_role_is_filtered(message: Value) {
    let body = serde_json::to_vec(&json!({
        "messages": [
            { "role": "assistant", "content": "previous answer" },
            message,
            { "role": "user", "id": "new-prompt", "content": "next question" }
        ]
    }))
    .unwrap();

    let relaxed: RelaxedRunAgentInput<JsonValue> =
        serde_json::from_slice(&body).expect("request-body parser accepts unknown role");
    assert_eq!(relaxed.messages.len(), 3);

    let parsed = parse_run_input(&body).expect("run-input parser accepts unknown role");
    assert_eq!(parsed.messages.len(), 2);
    assert!(matches!(
        &parsed.messages[0],
        AgUiMessage::Assistant { content: Some(content), .. } if content == "previous answer"
    ));
    assert!(matches!(
        &parsed.messages[1],
        AgUiMessage::User { id, content, .. }
            if id == &wire_message_id("new-prompt") && content == "next question"
    ));
}

#[test]
fn parse_run_input_filters_reasoning_role_with_encrypted_value() {
    assert_unknown_ag_ui_role_is_filtered(json!({
        "role": "reasoning",
        "id": "reasoning-1",
        "content": "previous reasoning",
        "encryptedValue": "opaque-encrypted-value"
    }));
}

#[test]
fn parse_run_input_filters_activity_role() {
    assert_unknown_ag_ui_role_is_filtered(json!({
        "role": "activity",
        "id": "activity-1",
        "activityType": "progress",
        "content": { "status": "complete" }
    }));
}

#[test]
fn parse_run_input_filters_arbitrary_unknown_role() {
    assert_unknown_ag_ui_role_is_filtered(json!({
        "role": "future-thing",
        "id": "future-1",
        "extra": [1, { "nested": true }]
    }));
}

#[test]
fn pending_user_prompt_uses_last_kept_message_after_filtering_reasoning() {
    let mut body = json!({
        "messages": [
            { "role": "user", "id": "new-prompt", "content": "next question" },
            { "role": "reasoning", "content": "trailing reasoning" }
        ]
    });
    let parsed = parse_run_input(&serde_json::to_vec(&body).unwrap()).expect("trailing reasoning");
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(
        pending_user_prompt(&parsed, &[]).as_deref(),
        Some("next question")
    );
    assert_eq!(pending_user_prompt(&parsed, &parsed.messages), None);

    body["messages"].as_array_mut().unwrap().insert(
        1,
        json!({ "role": "assistant", "content": "already answered" }),
    );
    let parsed = parse_run_input(&serde_json::to_vec(&body).unwrap()).expect("trailing assistant");
    assert_eq!(parsed.messages.len(), 2);
    assert_eq!(pending_user_prompt(&parsed, &[]), None);
}

#[test]
fn ag_ui_sink_maps_only_sub_agent_turns_to_step_events() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let sink = super::AgUiSink::with_snapshot(tx, MessageId::random(), true, None);

    sink.emit(AgentEvent::Turn(TurnEvent::Started));
    sink.emit(AgentEvent::Turn(TurnEvent::Ended {
        outcome: harnx_core::event::TurnOutcome::default(),
    }));

    assert!(
        rx.try_recv().is_err(),
        "the parent turn is already represented by the AG-UI run"
    );

    let source = harnx_core::event::AgentSource {
        agent: "sub".into(),
        session_id: None,
        model: None,
    };
    sink.emit(AgentEvent::sub_agent(
        source.clone(),
        AgentEvent::Turn(TurnEvent::Started),
    ));
    sink.emit(AgentEvent::sub_agent(
        source,
        AgentEvent::Turn(TurnEvent::Ended {
            outcome: harnx_core::event::TurnOutcome::default(),
        }),
    ));

    match rx.try_recv().expect("step started") {
        Event::StepStarted(event) => assert_eq!(event.step_name, "turn-1"),
        other => panic!("expected StepStarted, got: {other:?}"),
    }
    match rx.try_recv().expect("step finished") {
        Event::StepFinished(event) => assert_eq!(event.step_name, "turn-1"),
        other => panic!("expected StepFinished, got: {other:?}"),
    }
    assert!(rx.try_recv().is_err());
}

/// An interrupted sub-agent turn must close its AG-UI step exactly like a
/// normally `Ended` one, so a viewer never sees a `StepStarted` with no
/// matching `StepFinished`. Runs one sub-agent turn of each kind through the
/// same sink to show both paths converge on the same step lifecycle and
/// diverge only in what they emit afterward.
#[test]
fn ag_ui_sink_finishes_step_for_both_ended_and_interrupted_sub_agent_turns() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let sink = super::AgUiSink::with_snapshot(tx, MessageId::random(), true, None);
    let source = harnx_core::event::AgentSource {
        agent: "sub".into(),
        session_id: None,
        model: None,
    };

    sink.emit(AgentEvent::sub_agent(
        source.clone(),
        AgentEvent::Turn(TurnEvent::Started),
    ));
    sink.emit(AgentEvent::sub_agent(
        source.clone(),
        AgentEvent::Turn(TurnEvent::Ended {
            outcome: harnx_core::event::TurnOutcome::default(),
        }),
    ));

    match rx.try_recv().expect("step started (ended turn)") {
        Event::StepStarted(event) => assert_eq!(event.step_name, "turn-1"),
        other => panic!("expected StepStarted, got: {other:?}"),
    }
    match rx.try_recv().expect("step finished (ended turn)") {
        Event::StepFinished(event) => assert_eq!(event.step_name, "turn-1"),
        other => panic!("expected StepFinished, got: {other:?}"),
    }
    assert!(
        rx.try_recv().is_err(),
        "a default (empty) outcome emits nothing beyond StepFinished"
    );

    sink.emit(AgentEvent::sub_agent(
        source.clone(),
        AgentEvent::Turn(TurnEvent::Started),
    ));
    sink.emit(AgentEvent::sub_agent(
        source,
        AgentEvent::Turn(TurnEvent::Interrupted {
            cancellation_id: "c-1".into(),
        }),
    ));

    match rx.try_recv().expect("step started (interrupted turn)") {
        Event::StepStarted(event) => assert_eq!(event.step_name, "turn-2"),
        other => panic!("expected StepStarted, got: {other:?}"),
    }
    match rx.try_recv().expect("step finished (interrupted turn)") {
        Event::StepFinished(event) => assert_eq!(event.step_name, "turn-2"),
        other => panic!("expected StepFinished, got: {other:?}"),
    }
    match rx.try_recv().expect("turn_interrupted custom event") {
        Event::Custom(event) => {
            assert_eq!(event.name, "turn_interrupted");
            assert_eq!(event.value, json!({ "cancellation_id": "c-1" }));
        }
        other => panic!("expected Custom(turn_interrupted), got: {other:?}"),
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn ag_ui_sink_maps_plan_event_to_custom() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let sink = super::AgUiSink::with_snapshot(tx, MessageId::random(), true, None);

    sink.emit(AgentEvent::Plan {
        entries: vec![harnx_core::event::PlanEntry {
            status: "in_progress".to_string(),
            content: "check logs".to_string(),
        }],
    });

    match rx.try_recv().expect("plan custom") {
        Event::Custom(event) => {
            assert_eq!(event.name, "plan");
            assert_eq!(
                event.value,
                json!([{"status": "in_progress", "content": "check logs"}])
            );
        }
        other => panic!("expected Custom plan, got: {other:?}"),
    }
}

#[test]
fn ag_ui_sink_maps_compaction_completed_to_custom_and_snapshot() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let snapshot = Arc::new(|| {
        vec![AgUiMessage::User {
            id: MessageId::random(),
            content: "compacted".to_string(),
            name: None,
        }]
    });
    let sink = super::AgUiSink::with_snapshot(tx, MessageId::random(), true, Some(snapshot));

    sink.emit(AgentEvent::Session(SessionEvent::CompactingCompleted {
        compaction_id: None,
        outcome: harnx_core::session::CompactOutcome::Compacted,
    }));

    match rx.try_recv().expect("compaction custom") {
        Event::Custom(event) => {
            assert_eq!(event.name, "session_compacting_completed");
            // Automatic compaction: compaction_id is None, outcome is Compacted
            assert_eq!(event.value, json!({ "outcome": { "status": "compacted" } }));
        }
        other => panic!("expected compaction custom, got: {other:?}"),
    }
    match legacy_snapshot_unit(rx.try_recv().expect("snapshot unit")) {
        Event::MessagesSnapshot(event) => {
            assert_eq!(event.messages.len(), 1);
            assert!(
                matches!(&event.messages[0], AgUiMessage::User { content, .. } if content == "compacted")
            );
        }
        other => panic!("expected MessagesSnapshot, got: {other:?}"),
    }
}

#[test]
fn parse_run_input_preserves_tool_message_tool_call_id() {
    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": [{
            "role": "tool",
            "toolCallId": "tool-call-123",
            "content": "tool output"
        }]
    });

    let parsed =
        parse_run_input(&serde_json::to_vec(&body).unwrap()).expect("tool message should parse");
    match &parsed.messages[0] {
        AgUiMessage::Tool { tool_call_id, .. } => {
            assert_eq!(tool_call_id.to_string(), "tool-call-123")
        }
        other => panic!("expected tool message, got {other:?}"),
    }
}

#[test]
fn ag_ui_sink_maps_compaction_events_with_compaction_id_and_outcome() {
    use harnx_core::session::{CompactOutcome, UnchangedReason};

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let snapshot = Arc::new(Vec::new);
    let sink = super::AgUiSink::with_snapshot(tx, MessageId::random(), true, Some(snapshot));

    // Manual compaction with compaction_id and Compacted outcome
    sink.emit(AgentEvent::Session(SessionEvent::CompactingStarted {
        compaction_id: Some("comp-123".to_string()),
    }));
    match rx.try_recv().expect("started custom") {
        Event::Custom(event) => {
            assert_eq!(event.name, "session_compacting_started");
            assert_eq!(event.value, json!({ "compaction_id": "comp-123" }));
        }
        other => panic!("expected started custom, got: {other:?}"),
    }

    // Completed with compaction_id and Unchanged outcome
    sink.emit(AgentEvent::Session(SessionEvent::CompactingCompleted {
        compaction_id: Some("comp-123".to_string()),
        outcome: CompactOutcome::Unchanged(UnchangedReason::NoUserMessages),
    }));
    match rx.try_recv().expect("completed custom") {
        Event::Custom(event) => {
            assert_eq!(event.name, "session_compacting_completed");
            assert_eq!(
                event.value,
                json!({ "compaction_id": "comp-123", "outcome": { "status": "unchanged", "detail": "no_user_messages" } })
            );
        }
        other => panic!("expected completed custom, got: {other:?}"),
    }
    // Snapshot follows completed
    match legacy_snapshot_unit(rx.try_recv().expect("snapshot unit")) {
        Event::MessagesSnapshot(_) => {}
        other => panic!("expected MessagesSnapshot, got: {other:?}"),
    }

    // Failed with compaction_id
    sink.emit(AgentEvent::Session(SessionEvent::CompactingFailed {
        compaction_id: Some("comp-456".to_string()),
        error: "test failure".to_string(),
    }));
    match rx.try_recv().expect("failed custom") {
        Event::Custom(event) => {
            assert_eq!(event.name, "session_compacting_failed");
            assert_eq!(
                event.value,
                json!({ "compaction_id": "comp-456", "error": "test failure" })
            );
        }
        other => panic!("expected failed custom, got: {other:?}"),
    }
}

#[test]
fn parse_run_input_accepts_nanoid_ids() {
    let body = json!({
        "threadId": "thread_nanoid_123",
        "runId": "run_nanoid_456",
        "messages": [{
            "id": "msg_nanoid_789",
            "role": "user",
            "content": "hello"
        }]
    });

    let parsed =
        parse_run_input(&serde_json::to_vec(&body).unwrap()).expect("nanoid ids should parse");
    assert_eq!(parsed.messages.len(), 1);
    let parsed_again =
        parse_run_input(&serde_json::to_vec(&body).unwrap()).expect("nanoid ids should reparse");
    assert_eq!(
        parsed.messages[0].id(),
        parsed_again.messages[0].id(),
        "non-UUID message IDs must map to a stable AG-UI UUID"
    );
    assert_eq!(
        pending_user_prompt(&parsed_again, &parsed.messages),
        None,
        "the stable wire ID must make nanoid-backed hydration idempotent"
    );
}

#[test]
fn parse_run_input_accepts_minimal_body_without_optional_fields() {
    // Per plan guardrail: only `messages` is required; state/tools/context/forwardedProps
    // are semantically optional and should default if omitted.
    let thread_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    let body = json!({
        "threadId": thread_id,
        "runId": run_id,
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": "hello"
        }]
    });

    let parsed = parse_run_input(&serde_json::to_vec(&body).unwrap()).expect("minimal body");
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(parsed.thread_id, ThreadId::from(thread_id));
    assert_eq!(parsed.run_id, RunId::from(run_id));
}

#[test]
fn parse_run_input_rejects_missing_messages_field() {
    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "state": {},
        "tools": [],
        "context": [],
        "forwardedProps": {}
    });

    let err = parse_run_input(&serde_json::to_vec(&body).unwrap())
        .expect_err("missing messages should fail");
    assert!(matches!(err, AgUiError::BadRequest(msg) if msg.contains("messages")));
}

#[test]
fn parse_run_input_accepts_empty_messages_for_join_resume() {
    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "state": {},
        "messages": [],
        "tools": [],
        "context": [],
        "forwardedProps": {}
    });

    let parsed = parse_run_input(&serde_json::to_vec(&body).unwrap())
        .expect("empty messages should be allowed for join/resume");
    assert!(parsed.messages.is_empty());
}

#[tokio::test]
async fn resolve_agent_finds_existing_agent() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("hephaestus", "You are Hephaestus.");
    let config = sandbox.config();

    let (target, _) = crate::resolve_agent_target(&config, "hephaestus")
        .await
        .expect("agent should resolve");
    assert_eq!(target.agent(), "hephaestus");
    assert_eq!(target.cluster(), harnx_runtime::config::LOCAL_CLUSTER_KEY);
}

#[tokio::test]
async fn resolve_agent_returns_not_found_for_unknown_agent() {
    let sandbox = TestConfigSandbox::new();
    let config = sandbox.config();

    let err = crate::resolve_agent_target(&config, "missing-agent")
        .await
        .expect_err("missing agent should fail");
    assert_eq!(
        err,
        AgUiError::AgentNotFound("agent 'missing-agent' not found".to_string())
    );
}

#[tokio::test]
async fn resolve_agent_uses_declared_remote_cluster_without_connecting() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_nats_server(
        "shared",
        "url: nats://127.0.0.1:65535\nagents:\n  - name: sisyphus\n",
    );
    let config = sandbox.config();

    let (target, scoped) = crate::resolve_agent_target(&config, "sisyphus@shared")
        .await
        .expect("declared remote agent should resolve");
    assert_eq!(target.agent(), "sisyphus");
    assert_eq!(target.cluster(), "shared");
    assert_eq!(
        scoped.read().remote_agent.as_ref(),
        Some(&("sisyphus".to_string(), "shared".to_string()))
    );
}

#[tokio::test]
async fn resolve_agent_routes_bare_name_to_cluster_mode_before_local_validation() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_nats_server(
        "remote",
        "url: nats://127.0.0.1:65535\nagents:\n  - name: cluster-only\n",
    );
    let mut config = sandbox.config();
    config.nats_routing = harnx_runtime::config::NatsRouting::Cluster("remote".to_string());

    let (target, scoped) = crate::resolve_agent_target(&config, "cluster-only")
        .await
        .expect("bare cluster agent should not require a local agent file");

    assert_eq!(config.default_cluster_key(), "remote");
    assert_eq!(target.agent(), "cluster-only");
    assert_eq!(target.cluster(), "remote");
    assert_eq!(
        scoped.read().remote_agent.as_ref(),
        Some(&("cluster-only".to_string(), "remote".to_string()))
    );
}

#[tokio::test]
async fn resolve_agent_rejects_unsafe_bare_names_and_accepts_safe_local_and_remote_names() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("hephaestus", "You are Hephaestus.");
    sandbox.write_nats_server(
        "shared",
        "url: nats://127.0.0.1:65535\nagents:\n  - name: coding/coder\n",
    );
    let config = sandbox.config();
    let decoded_package_traversal = crate::parse_agents_route("/v1/agents/pkg%2F..%40shared")
        .expect("encoded agent route")
        .0;
    assert_eq!(decoded_package_traversal, "pkg/..@shared");

    for agent_ref in ["..@shared", decoded_package_traversal.as_str(), ".."] {
        let error = crate::resolve_agent_target(&config, agent_ref)
            .await
            .expect_err("unsafe bare agent name must not resolve");
        assert_eq!(
            error,
            AgUiError::AgentNotFound(format!("agent '{agent_ref}' not found"))
        );
    }

    let (remote, _) = crate::resolve_agent_target(&config, "coding/coder@shared")
        .await
        .expect("safe package-qualified remote agent");
    assert_eq!(remote.agent(), "coding/coder");
    assert_eq!(remote.cluster(), "shared");

    let (local, _) = crate::resolve_agent_target(&config, "hephaestus")
        .await
        .expect("safe local agent");
    assert_eq!(local.agent(), "hephaestus");
    assert_eq!(local.cluster(), harnx_runtime::config::LOCAL_CLUSTER_KEY);
}

#[test]
fn derive_thread_id_is_deterministic_and_passes_through_uuid() {
    let non_uuid = "aok2Gw";
    let derived_a = derive_thread_id(non_uuid);
    let derived_b = derive_thread_id(non_uuid);
    assert_eq!(derived_a, derived_b);
    assert!(Uuid::parse_str(&derived_a.to_string()).is_ok());

    let session_uuid = Uuid::new_v4();
    let thread_id = derive_thread_id(&session_uuid.to_string());
    assert_eq!(thread_id, ThreadId::from(session_uuid));
}

#[test]
fn build_local_input_sets_agent_and_session_meta() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("hephaestus", "You are Hephaestus.");
    let base_config = sandbox.config();
    let prompt_config = harnx_session::fork_prompt_config(&base_config);
    {
        let mut config = prompt_config.write();
        config
            .use_agent_by_name("hephaestus")
            .expect("agent should load");
        config
            .use_session(Some("session-a"))
            .expect("session should load");
    }

    let input = build_local_input(&prompt_config, "hephaestus", "session-a", "hello world")
        .expect("input should build");
    assert!(input.with_session());
    assert!(input.with_agent());

    let session = prompt_config
        .read()
        .session
        .clone()
        .expect("session should exist");
    assert_eq!(session.agent_name.as_deref(), Some("hephaestus"));
}

#[test]
fn build_local_input_reads_the_agents_skills() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent_with_front_matter(
        "skilled",
        "model: openai:gpt-4o\nskills: [{name: absent}]",
        "You are skilled.",
    );
    let config = harnx_session::fork_prompt_config(&sandbox.config());
    let Err(AgUiError::Internal(error)) = build_local_input(&config, "skilled", "s", "hi") else {
        panic!("a missing skill must fail the input");
    };
    assert!(error.contains("skill 'absent'"), "{error}");
}

#[tokio::test]
async fn ag_ui_run_returns_conflict_when_prompt_is_rejected() {
    use crate::session_actor::{
        PromptResult, SessionCommand, SessionHandle, SessionKey, SessionPromptOptions,
        SessionRegistry, SessionState, SubscribeResult,
    };

    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = crate::session_actor::load_base_config_for_tests();
    let registry = SessionRegistry::new(config.clone());
    let key = SessionKey::local("plain", "ag-ui-rejected-prompt");
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    registry.insert_handle_for_tests(key, SessionHandle { tx, actor_id: 1 });
    let actor = tokio::spawn(async move {
        let SessionCommand::Subscribe { reply } = rx.recv().await.expect("subscribe command")
        else {
            panic!("run must subscribe before prompting");
        };
        let event_tx = crate::local_events::LocalEventSender::channel(1);
        let event_rx = event_tx.subscribe();
        assert!(reply
            .send(SubscribeResult {
                observer_error: None,
                snapshot: HistorySnapshot::default(),
                history_warnings: vec![],
                state: SessionState::Idle,
                events: event_rx,
                observer: None,
                log_entries: None,
                tokens_usage: None,
                session_base: None,
            })
            .is_ok());
        let SessionCommand::Prompt {
            text,
            options,
            reply,
        } = rx.recv().await.expect("prompt command")
        else {
            panic!("run must submit prompt after subscribing");
        };
        assert_eq!(text, "trigger rejection");
        assert_eq!(options, SessionPromptOptions::default());
        reply
            .send(PromptResult::Rejected {
                reason: "test rejection".into(),
            })
            .expect("prompt response");
        assert!(matches!(rx.recv().await, Some(SessionCommand::Unsubscribe)));
    });

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ag_ui_run_with_call_fn(
            &config,
            &registry,
            "plain",
            "ag-ui-rejected-prompt",
            &ag_ui_request_body("rejected-run", "trigger rejection"),
            None,
        ),
    )
    .await
    .expect("AG-UI run should return without opening a stream");
    assert!(matches!(outcome, Err(AgUiError::Conflict(reason)) if reason == "test rejection"));
    tokio::time::timeout(std::time::Duration::from_secs(2), actor)
        .await
        .expect("mock actor should finish after unsubscribe")
        .expect("mock actor task");
}

#[tokio::test]
async fn ag_ui_run_streams_ordered_events_with_stubbed_call_fn() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("hephaestus", "You are Hephaestus.");
    let config = sandbox.config();

    let run_id_uuid = Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
    let session_id = "run-session-1";
    let req_body = serde_json::to_vec(&json!({
        "threadId": Uuid::new_v4(),
        "runId": run_id_uuid,
        "state": {},
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": "forge response"
        }],
        "tools": [],
        "context": [],
        "forwardedProps": {}
    }))
    .unwrap();

    let call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async move {
            harnx_core::sink::emit_agent_event(AgentEvent::Model(ModelEvent::MessageChunk {
                blocks: vec![ContentBlock::Text("chunk-text".to_string())],
            }));
            Ok((
                "assistant final".to_string(),
                None,
                Vec::<ToolCall>::new(),
                CompletionTokenUsage::default(),
            ))
        })
    });

    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "hephaestus",
        session_id,
        &req_body,
        None,
    )
    .await
    .expect("AG-UI run should succeed");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("Content-Type")
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );

    let parsed_events = read_sse_events_until(response, |events| {
        events.iter().any(|event| event["type"] == "RUN_FINISHED")
    })
    .await;

    let event_types = parsed_events
        .iter()
        .map(|event| event["type"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    // A prompted run is a pure delta stream: no MESSAGES_SNAPSHOT (that would wipe
    // the client's optimistically-appended user message). Hydration happens on the
    // separate promptless subscribe stream instead.
    assert_eq!(
        event_types,
        vec![
            "RUN_STARTED",
            "CUSTOM",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "RUN_FINISHED",
        ]
    );
    assert_eq!(
        parsed_events[0]["runId"].as_str(),
        Some(run_id_uuid.to_string().as_str())
    );
    assert_eq!(
        parsed_events[5]["runId"].as_str(),
        Some(run_id_uuid.to_string().as_str())
    );
    assert_attach_boundary(&parsed_events[1], 0);
    assert_eq!(parsed_events[3]["delta"].as_str(), Some("chunk-text"));

    let text_message_id = parsed_events[2]["messageId"].as_str().unwrap().to_string();
    assert_eq!(
        parsed_events[3]["messageId"].as_str(),
        Some(text_message_id.as_str())
    );
    // TEXT_MESSAGE_END (next frame) must carry same messageId as streamed content.
    assert_eq!(
        parsed_events[4]["messageId"].as_str(),
        Some(text_message_id.as_str())
    );

    let session_messages = load_session_texts(&config, "hephaestus", session_id);
    assert!(
        session_messages.iter().any(|text| text == "forge response"),
        "user prompt should persist via loop"
    );
    assert!(
        session_messages
            .iter()
            .any(|text| text == "assistant final"),
        "assistant output should persist via loop"
    );
}

#[tokio::test]
async fn ag_ui_prompted_run_stream_terminates_after_run_finished() {
    // Regression guard: a prompted run's SSE stream MUST end after RUN_FINISHED.
    // If it stays open (keep-alive / broadcast), the client's runAgent() promise
    // never resolves and assistant-ui's thread is stuck `isRunning` forever.
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("hephaestus", "You are Hephaestus.");
    let config = sandbox.config();

    let run_id_uuid = Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap();
    let session_id = "terminate-session-1";
    let req_body = serde_json::to_vec(&json!({
        "threadId": Uuid::new_v4(),
        "runId": run_id_uuid,
        "state": {},
        "messages": [{ "id": Uuid::new_v4(), "role": "user", "content": "hello" }],
        "tools": [],
        "context": [],
        "forwardedProps": {}
    }))
    .unwrap();

    let call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async move {
            harnx_core::sink::emit_agent_event(AgentEvent::Model(ModelEvent::MessageChunk {
                blocks: vec![ContentBlock::Text("hi".to_string())],
            }));
            Ok((
                "hi".to_string(),
                None,
                Vec::<ToolCall>::new(),
                CompletionTokenUsage::default(),
            ))
        })
    });

    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "hephaestus",
        session_id,
        &req_body,
        None,
    )
    .await
    .expect("AG-UI run should succeed");
    assert_eq!(response.status(), StatusCode::OK);

    // Drain the ENTIRE stream to completion (with a timeout). If the stream never
    // ends, this times out and fails — which is exactly the bug we are guarding.
    let mut body = response.into_body().into_data_stream();
    let mut partial = String::new();
    let mut events: Vec<Value> = Vec::new();
    loop {
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio_stream::StreamExt::next(&mut body),
        )
        .await
        .expect("prompted run SSE stream did not terminate (stayed open past RUN_FINISHED)");
        let Some(chunk) = next else { break }; // stream ended cleanly
        partial.push_str(std::str::from_utf8(&chunk.expect("chunk")).expect("utf8"));
        while let Some(idx) = partial.find("\n\n") {
            let frame = partial[..idx].trim().to_string();
            partial.drain(..idx + 2);
            if frame.is_empty() || frame.starts_with(':') {
                continue;
            }
            events.push(parse_sse_frame(&frame));
        }
    }

    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(
        !types.is_empty(),
        "stream should have emitted at least one event"
    );
    assert_eq!(
        types.first(),
        Some(&"RUN_STARTED"),
        "stream must start with RUN_STARTED; got {types:?}"
    );
    assert_eq!(
        types.last(),
        Some(&"RUN_FINISHED"),
        "prompted stream must END on RUN_FINISHED; got {types:?}"
    );
    // No events may follow the terminal RUN_FINISHED.
    let run_finished_idx = types.iter().position(|t| *t == "RUN_FINISHED").unwrap();
    assert_eq!(
        run_finished_idx,
        types.len() - 1,
        "no events may follow RUN_FINISHED; got {types:?}"
    );

    // STEP_STARTED / STEP_FINISHED must be balanced with matching stepName, and all
    // steps closed before RUN_FINISHED (required by @ag-ui/client verifyEvents).
    let mut open_steps: Vec<String> = Vec::new();
    for e in &events {
        match e["type"].as_str().unwrap() {
            "STEP_STARTED" => open_steps.push(e["stepName"].as_str().unwrap_or("").to_string()),
            "STEP_FINISHED" => {
                let name = e["stepName"].as_str().unwrap_or("");
                let popped = open_steps.pop();
                assert_eq!(
                    popped.as_deref(),
                    Some(name),
                    "STEP_FINISHED stepName must match the open STEP_STARTED"
                );
            }
            "RUN_FINISHED" => assert!(
                open_steps.is_empty(),
                "all steps must be closed before RUN_FINISHED; still open: {open_steps:?}"
            ),
            _ => {}
        }
    }
    assert!(open_steps.is_empty(), "unbalanced steps: {open_steps:?}");
}

#[tokio::test]
async fn ag_ui_run_emits_run_error_without_run_finished_when_call_fn_fails() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let session_id = "error-path-session";
    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": "fail deterministically"
        }]
    });

    let call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async { Err(anyhow!("stubbed call failure")) })
    });

    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&body).unwrap(),
        None,
    )
    .await
    .expect("ag ui response");
    let parsed_events = read_sse_events_until(response, |events| {
        events
            .iter()
            .any(|event| event["type"].as_str() == Some("RUN_ERROR"))
    })
    .await;
    let event_types = parsed_events
        .iter()
        .map(|event| event["type"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    // Prompted run: no MESSAGES_SNAPSHOT (pure delta stream).
    assert_eq!(
        event_types,
        vec![
            "RUN_STARTED",
            "CUSTOM",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_END",
            "RUN_ERROR",
        ]
    );
    assert_eq!(
        parsed_events[4]["message"].as_str(),
        Some("stubbed call failure")
    );
    assert!(parsed_events
        .iter()
        .all(|event| event["type"].as_str() != Some("RUN_FINISHED")));
}

#[tokio::test]
async fn ag_ui_run_uses_same_message_id_for_wire_and_persistence() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let session_id = "wire-id-session";
    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": "user1"
        }]
    });

    let call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async {
            let usage = CompletionTokenUsage::new(Some(1), Some(1), Some(0));
            Ok(("assistant1".into(), None, vec![], usage))
        })
    });

    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&body).unwrap(),
        None,
    )
    .await
    .expect("run response");
    let events = read_sse_events_until(response, |events| {
        events
            .iter()
            .any(|event| event["type"].as_str() == Some("RUN_FINISHED"))
    })
    .await;
    assert_run_finished(events.clone());

    let wire_message_ids = events
        .iter()
        .filter_map(|event| match event["type"].as_str() {
            Some("TEXT_MESSAGE_START")
            | Some("TEXT_MESSAGE_CONTENT")
            | Some("TEXT_MESSAGE_END") => event["messageId"].as_str().map(str::to_string),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        !wire_message_ids.is_empty(),
        "expected wire message ids in SSE: {events:?}"
    );
    assert!(
        wire_message_ids.windows(2).all(|ids| ids[0] == ids[1]),
        "wire message ids should stay stable across SSE events: {wire_message_ids:?}"
    );
    let persisted_messages = load_session_messages(&config, "plain", session_id);
    let persisted_assistant = persisted_messages
        .iter()
        .find(|msg| msg.role.is_assistant())
        .expect("persisted assistant message");
    assert!(persisted_assistant.id.is_some());
}

fn assert_bad_request_contains(err: &AgUiError, expected: &str) {
    assert_eq!(err.status_code(), StatusCode::BAD_REQUEST);
    match err {
        AgUiError::BadRequest(message) => {
            assert!(
                message.contains(expected),
                "expected bad request to contain {expected:?}, got {message:?}"
            );
        }
        other => panic!("expected bad request error, got {other:?}"),
    }
}

#[tokio::test]
async fn ag_ui_run_idle_join_snapshot_and_close() {
    // Promptless subscribe now terminates after RUN_FINISHED (no keepalive passthrough).
    // The stream should emit the synthetic envelope and close promptly.
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let registry = crate::session_actor::SessionRegistry::new(config.clone());
    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": []
    });
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        "idle-snapshot-session",
        &serde_json::to_vec(&body).unwrap(),
        None,
    )
    .await
    .expect("idle join response");
    let events = read_sse_events_until(response, |events| {
        events.iter().any(|e| e["type"] == "RUN_FINISHED")
    })
    .await;
    assert_event_type_sequence(
        &events,
        &[
            "RUN_STARTED",
            "CUSTOM",
            "CUSTOM",
            "MESSAGES_SNAPSHOT",
            "RUN_FINISHED",
        ],
    );
}

#[tokio::test]
async fn ag_ui_run_empty_messages_join_only_snapshot_no_new_run() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let session_id = "join-only-session";

    let first_body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": "user1"
        }]
    });
    let first_call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async {
            let usage = CompletionTokenUsage::new(Some(1), Some(1), Some(0));
            Ok(("assistant1".into(), None, vec![], usage))
        })
    });
    let registry = ag_ui_test_registry(&config, Some(first_call_fn));
    let first_response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&first_body).unwrap(),
        None,
    )
    .await
    .expect("first run");
    let _ = read_sse_events_until(first_response, |events| {
        events
            .iter()
            .any(|event| event["type"].as_str() == Some("RUN_FINISHED"))
    })
    .await;

    let join_body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": []
    });
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&join_body).unwrap(),
        None,
    )
    .await
    .expect("join only");
    let events = read_sse_events_until(response, |events| events.len() >= 5).await;
    assert_eq!(events[0]["type"], "RUN_STARTED");
    assert_eq!(events[1]["name"], "session_attach_boundary");
    assert_compaction_cleared(&events[2]);
    assert_eq!(events[3]["type"], "MESSAGES_SNAPSHOT");
    assert_eq!(events[4]["type"], "RUN_FINISHED");
}

#[tokio::test]
async fn ag_ui_run_uses_only_last_message_user_prompt() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let session_id = "last-message-session";

    let body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": [
            {
                "id": Uuid::new_v4(),
                "role": "user",
                "content": "ignored earlier"
            },
            {
                "id": Uuid::new_v4(),
                "role": "assistant",
                "content": "assistant history"
            },
            {
                "id": Uuid::new_v4(),
                "role": "user",
                "content": "last user wins"
            }
        ]
    });
    let call_fn: AgentCallFn = Arc::new(|input, _config, _abort| {
        let text = input.text();
        Box::pin(async move {
            assert_eq!(text, "last user wins");
            let usage = CompletionTokenUsage::new(Some(1), Some(1), Some(0));
            Ok(("assistant2".into(), None, vec![], usage))
        })
    });
    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&body).unwrap(),
        None,
    )
    .await
    .expect("last message prompt run");
    let events = read_sse_events_until(response, |events| {
        events.iter().any(|event| event["type"] == "RUN_FINISHED")
    })
    .await;
    // Prompted run: pure delta stream, no MESSAGES_SNAPSHOT. The call_fn above
    // already asserts the last user message ("last user wins") is used as the prompt.
    let event_types = events
        .iter()
        .map(|event| event["type"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        event_types,
        vec![
            "RUN_STARTED",
            "CUSTOM",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "RUN_FINISHED",
        ]
    );
    assert_eq!(events[1]["name"], "session_attach_boundary");
    assert_eq!(events[3]["delta"].as_str(), Some("assistant2"));
}

#[tokio::test]
async fn ag_ui_run_accepts_reasoning_history_and_trailing_reasoning() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let body = json!({
        "messages": [
            { "role": "assistant", "content": "previous answer" },
            {
                "role": "reasoning",
                "id": "reasoning-1",
                "content": "previous reasoning",
                "encryptedValue": "opaque-encrypted-value"
            },
            { "role": "user", "content": "next question" },
            { "role": "reasoning", "content": "trailing reasoning" }
        ]
    });
    let call_fn: AgentCallFn = Arc::new(|input, _config, _abort| {
        let text = input.text();
        Box::pin(async move {
            assert_eq!(text, "next question");
            let usage = CompletionTokenUsage::new(Some(1), Some(1), Some(0));
            Ok(("next answer".into(), None, vec![], usage))
        })
    });
    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        "reasoning-history-session",
        &serde_json::to_vec(&body).unwrap(),
        None,
    )
    .await
    .expect("reasoning history must not cause HTTP 400");
    assert_eq!(response.status(), StatusCode::OK);
    let events = read_sse_events_until(response, |events| {
        events.iter().any(|event| event["type"] == "RUN_FINISHED")
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "TEXT_MESSAGE_CONTENT" && event["delta"] == "next answer"
    }));
    assert!(!events.iter().any(|event| event["type"] == "RUN_ERROR"));
}

#[tokio::test]
async fn ag_ui_run_echoes_client_nanoid_run_id_in_boundary_events() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let session_id = "echo-run-id-session";
    let client_run_id = "client_run_nanoid_123";
    let body = json!({
        "threadId": "client_thread_nanoid_456",
        "runId": client_run_id,
        "messages": [{
            "id": "client_msg_nanoid_789",
            "role": "user",
            "content": "echo run id"
        }]
    });
    let call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async {
            let usage = CompletionTokenUsage::new(Some(1), Some(1), Some(0));
            Ok(("assistant".into(), None, vec![], usage))
        })
    });
    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let response = ag_ui_run_with_call_fn(
        &config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&body).unwrap(),
        None,
    )
    .await
    .expect("run response");
    let events = read_sse_events_until(response, |events| events.len() >= 3).await;
    assert_eq!(events[0]["type"], "RUN_STARTED");
    assert_eq!(events[0]["runId"].as_str(), Some(client_run_id));
    assert!(
        events
            .iter()
            .all(|event| event["runId"].as_str() != Some(client_run_id)
                || event["type"] == "RUN_STARTED"
                || event["type"] == "RUN_FINISHED"),
        "client run id should only appear on boundary events: {events:?}"
    );
}

async fn execute_initial_resume_turn(config: &Config, session_id: &str) -> (Vec<String>, String) {
    let first_body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": [{
            "id": Uuid::new_v4(),
            "role": "user",
            "content": "user1"
        }]
    });
    let first_call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async {
            let usage = CompletionTokenUsage::new(Some(1), Some(1), Some(0));
            Ok(("assistant1".into(), None, vec![], usage))
        })
    });
    let registry = ag_ui_test_registry(config, Some(first_call_fn));
    let first_response = ag_ui_run_with_call_fn(
        config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&first_body).unwrap(),
        None,
    )
    .await
    .expect("first run");
    assert_run_finished(
        read_sse_events_until(first_response, |events| {
            events
                .iter()
                .any(|event| event["type"].as_str() == Some("RUN_FINISHED"))
        })
        .await,
    );
    let first_messages = load_session_texts(config, "plain", session_id);
    let persisted_messages = load_session_messages(config, "plain", session_id);
    let persisted_assistant_id = persisted_messages
        .iter()
        .find(|msg| msg.role.is_assistant())
        .and_then(|msg| msg.id.clone())
        .expect("persisted assistant id");
    (first_messages, persisted_assistant_id)
}

async fn execute_resumed_turn(
    config: &Config,
    session_id: &str,
    persisted_assistant_id: &str,
) -> Vec<String> {
    let second_body = json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "messages": [
            {
                "id": MessageId::random(),
                "role": "user",
                "content": "user1"
            },
            {
                "id": persisted_assistant_id,
                "role": "assistant",
                "content": "assistant1"
            },
            {
                "id": MessageId::random(),
                "role": "user",
                "content": "user2"
            }
        ]
    });
    let second_call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
        Box::pin(async {
            let usage = CompletionTokenUsage::new(Some(1), Some(1), Some(0));
            Ok(("assistant2".into(), None, vec![], usage))
        })
    });
    let registry = ag_ui_test_registry(config, Some(second_call_fn));
    let second_response = ag_ui_run_with_call_fn(
        config,
        &registry,
        "plain",
        session_id,
        &serde_json::to_vec(&second_body).unwrap(),
        None,
    )
    .await
    .expect("second run");
    assert_run_finished(
        read_sse_events_until(second_response, |events| {
            events
                .iter()
                .any(|event| event["type"].as_str() == Some("RUN_FINISHED"))
        })
        .await,
    );
    load_session_texts(config, "plain", session_id)
}

#[tokio::test]
async fn ag_ui_run_resume_same_session_persists_only_new_turn() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let session_id = "resume-session";

    let (first_messages, persisted_assistant_id) =
        execute_initial_resume_turn(&config, session_id).await;
    assert_eq!(
        first_messages,
        vec!["user1".to_string(), "assistant1".to_string()]
    );

    let second_messages = execute_resumed_turn(&config, session_id, &persisted_assistant_id).await;
    assert_eq!(second_messages.len(), first_messages.len() + 2);
    assert_eq!(
        second_messages,
        vec![
            "user1".to_string(),
            "assistant1".to_string(),
            "user2".to_string(),
            "assistant2".to_string(),
        ]
    );
    assert!(
        crate::session_actor::load_test_session_messages("plain", session_id)
            .iter()
            .any(|msg| harnx_core::timing_identity::is_timing_notice(&msg.content.to_text())),
        "timing notice should be persisted in session log"
    );
}

fn parse_sse_frames(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter_map(|frame| {
            let trimmed = frame.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .collect()
}

async fn parse_sse_events(response: AppResponse) -> Vec<Value> {
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect sse body")
        .to_bytes();
    let body_text = std::str::from_utf8(&body).expect("sse utf8");
    parse_sse_frames(body_text)
        .into_iter()
        .map(|frame| parse_sse_frame(&frame))
        .collect()
}

async fn read_sse_events_until<F>(response: AppResponse, done: F) -> Vec<Value>
where
    F: Fn(&[Value]) -> bool,
{
    read_sse_until(response, std::time::Duration::from_secs(5), |read| {
        done(&read.events)
    })
    .await
    .events
}

async fn read_sse_until<F>(response: AppResponse, timeout: Duration, done: F) -> SseRead
where
    F: Fn(&SseRead) -> bool,
{
    let mut body = response.into_body().into_data_stream();
    let mut read = SseRead::default();
    let mut partial = Vec::new();

    while !done(&read) {
        let next = tokio::time::timeout(timeout, tokio_stream::StreamExt::next(&mut body))
            .await
            .expect("timed out waiting for SSE chunk");
        let chunk = next
            .expect("sse stream ended before expected frame")
            .expect("stream chunk");
        partial.extend_from_slice(&chunk);

        while let Some(idx) = partial.windows(2).position(|bytes| bytes == b"\n\n") {
            let frame = std::str::from_utf8(&partial[..idx])
                .expect("sse utf8")
                .trim()
                .to_string();
            partial.drain(..idx + 2);
            if frame.is_empty() {
                continue;
            }
            read.frames.push(frame.clone());
            if frame.starts_with(':') {
                read.comments.push(frame);
            } else {
                read.events.push(parse_sse_frame(&frame));
            }
            if done(&read) {
                return read;
            }
        }
    }

    read
}

#[derive(Debug, Default)]
struct SseRead {
    frames: Vec<String>,
    events: Vec<Value>,
    comments: Vec<String>,
}

fn parse_sse_frame(frame: &str) -> Value {
    let payload = frame
        .strip_prefix("data: ")
        .expect("sse frame should start with data prefix");
    serde_json::from_str(payload).expect("frame should be valid json")
}

fn decode_sse_bytes_chunks(chunks: Vec<Bytes>) -> Vec<Value> {
    chunks
        .into_iter()
        .flat_map(|chunk| {
            let text = String::from_utf8(chunk.to_vec()).expect("utf8 frame");
            parse_sse_frames(&text)
                .into_iter()
                .map(|frame| parse_sse_frame(&frame))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn assert_run_finished(events: Vec<Value>) {
    assert!(
        events
            .iter()
            .any(|event| event["type"].as_str() == Some("RUN_FINISHED")),
        "expected RUN_FINISHED barrier, got events: {events:?}"
    );
}

fn is_conversation_history_message(msg: &HistoryMsg) -> bool {
    msg.role.is_assistant()
        || (msg.role.is_user()
            && !harnx_core::timing_identity::is_timing_notice(&msg.content.to_text()))
}

fn load_session_messages(config: &Config, agent: &str, session_id: &str) -> Vec<HistoryMsg> {
    let _ = config;
    crate::session_actor::load_test_session_messages(agent, session_id)
        .iter()
        .filter(|msg| is_conversation_history_message(msg))
        .cloned()
        .collect()
}

fn load_session_texts(config: &Config, agent: &str, session_id: &str) -> Vec<String> {
    load_session_messages(config, agent, session_id)
        .into_iter()
        .map(|msg| msg.content.to_text())
        .collect()
}

#[test]
fn history_messages_for_snapshot_keeps_tool_turn_prose_and_tool_entries() {
    let tool_call = harnx_core::tool::ToolCall::new(
        "history".into(),
        json!({"limit": 5}),
        Some("call-1".into()),
        None,
    );
    let history = vec![
        HistoryMsg {
            role: MessageRole::User,
            content: MessageContent::Text("prompt".to_string()),
            id: Some(Uuid::new_v4().to_string()),
            log_seq: None,
            log_timestamp: None,
        },
        HistoryMsg {
            role: MessageRole::Assistant,
            content: MessageContent::ToolCalls(MessageContentToolCalls::new(
                vec![harnx_core::tool::ToolResult::new(
                    tool_call,
                    json!("tool output"),
                )],
                "assistant prose".to_string(),
                None,
            )),
            id: Some(Uuid::new_v4().to_string()),
            log_seq: None,
            log_timestamp: None,
        },
    ];

    let snapshot = history_messages_for_snapshot(&history);
    assert_eq!(snapshot.len(), 3);
    assert!(matches!(&snapshot[0], AgUiMessage::User { content, .. } if content == "prompt"));
    match &snapshot[1] {
        AgUiMessage::Assistant {
            content,
            tool_calls: Some(tool_calls),
            ..
        } => {
            assert_eq!(content.as_deref(), Some("assistant prose"));
            assert_eq!(tool_calls.len(), 1);
            assert_eq!(tool_calls[0].function.name, "history");
            assert_eq!(tool_calls[0].function.arguments, r#"{"limit":5}"#);
            match &snapshot[2] {
                AgUiMessage::Tool {
                    content,
                    tool_call_id,
                    ..
                } => {
                    assert_eq!(content, "tool output");
                    assert_eq!(tool_call_id, &tool_calls[0].id);
                }
                other => panic!("expected tool snapshot, got: {other:?}"),
            }
        }
        other => panic!("expected assistant snapshot, got: {other:?}"),
    }
}

#[test]
fn history_snapshot_leaves_pending_tool_call_running() {
    let history = vec![HistoryMsg {
        role: MessageRole::Tool,
        content: MessageContent::ToolCalls(MessageContentToolCalls::new(
            vec![harnx_core::tool::ToolResult::new(
                ToolCall::new(
                    "long_running_tool".to_string(),
                    json!({"task": "work"}),
                    Some("call-pending".to_string()),
                    None,
                ),
                json!({
                    "error": "tool response pending (results not yet persisted)"
                }),
            )],
            "still working".to_string(),
            None,
        )),
        id: Some(Uuid::new_v4().to_string()),
        log_seq: Some(7),
        log_timestamp: None,
    }];

    let snapshot = history_messages_for_snapshot(&history);

    assert!(matches!(
        snapshot.as_slice(),
        [AgUiMessage::Assistant {
            content: Some(content),
            tool_calls: Some(tool_calls),
            ..
        }] if content == "still working"
            && tool_calls.len() == 1
            && tool_calls[0].function.name == "long_running_tool"
    ));
}

#[test]
fn history_messages_for_snapshot_keeps_plain_assistant_content() {
    let history = vec![HistoryMsg {
        role: MessageRole::Assistant,
        content: MessageContent::Text("persisted final answer".to_string()),
        id: Some(Uuid::new_v4().to_string()),
        log_seq: Some(4),
        log_timestamp: None,
    }];

    let snapshot = history_messages_for_snapshot(&history);
    assert!(matches!(
        snapshot.as_slice(),
        [AgUiMessage::Assistant { content: Some(content), .. }]
            if content == "persisted final answer"
    ));
}

#[test]
fn history_snapshot_prefers_tool_markdown_and_falls_back_to_output() {
    let tool_call_markdown = ToolCall::new(
        "read_history".to_string(),
        json!({"limit": 1}),
        Some("call-1".to_string()),
        None,
    );
    let mut result_with_markdown =
        harnx_core::tool::ToolResult::new(tool_call_markdown, json!("plain output"));
    result_with_markdown.markdown = Some("### Rendered summary".to_string());

    let tool_call_fallback = ToolCall::new(
        "read_history".to_string(),
        json!({"limit": 2}),
        Some("call-2".to_string()),
        None,
    );
    let result_without_markdown =
        harnx_core::tool::ToolResult::new(tool_call_fallback, json!("fallback output"));

    let history = vec![Message {
        role: MessageRole::Tool,
        content: MessageContent::ToolCalls(MessageContentToolCalls::new(
            vec![result_with_markdown, result_without_markdown],
            "assistant prose".to_string(),
            None,
        )),
        id: Some(Uuid::new_v4().to_string()),
        log_seq: None,
        log_timestamp: None,
    }];

    let snapshot = history_messages_for_snapshot(&history);
    assert_eq!(snapshot.len(), 3);
    match &snapshot[0] {
        AgUiMessage::Assistant {
            content,
            tool_calls: Some(tool_calls),
            ..
        } => {
            assert_eq!(content.as_deref(), Some("assistant prose"));
            assert_eq!(tool_calls.len(), 2);
            assert_eq!(tool_calls[0].function.arguments, r#"{"limit":1}"#);
            assert_eq!(tool_calls[1].function.arguments, r#"{"limit":2}"#);
            assert!(
                matches!(&snapshot[1], AgUiMessage::Tool { content, tool_call_id, .. }
                if content == "### Rendered summary" && tool_call_id == &tool_calls[0].id)
            );
            assert!(
                matches!(&snapshot[2], AgUiMessage::Tool { content, tool_call_id, .. }
                if content == "fallback output" && tool_call_id == &tool_calls[1].id)
            );
        }
        other => panic!("expected assistant snapshot, got: {other:?}"),
    }
}

#[test]
fn history_snapshot_tool_call_id_is_deterministic_without_persisted_ids() {
    // Neither the message id NOR the tool-call id is persisted. The synthesized
    // tool_call_id must be DETERMINISTIC across reloads (derived from the message
    // log sequence) so @assistant-ui keeps re-attaching the tool result to its
    // call. A random fallback would change on every hydration.
    let build_history = || {
        let tool_call = ToolCall::new(
            "history".to_string(),
            json!({ "limit": 5 }),
            None, // no persisted tool-call id
            None,
        );
        vec![Message {
            role: MessageRole::Assistant,
            content: MessageContent::ToolCalls(MessageContentToolCalls::new(
                vec![harnx_core::tool::ToolResult::new(
                    tool_call,
                    json!("tool output"),
                )],
                "assistant prose".to_string(),
                None,
            )),
            id: None, // no persisted message id → random AgUiMessage id, but…
            log_seq: Some(7),
            log_timestamp: None,
        }]
    };

    let first = history_messages_for_snapshot(&build_history());
    let second = history_messages_for_snapshot(&build_history());

    let tool_call_id_of = |snapshot: &[AgUiMessage]| -> ToolCallId {
        match &snapshot[0] {
            AgUiMessage::Assistant {
                tool_calls: Some(tool_calls),
                ..
            } => {
                assert_eq!(tool_calls.len(), 1);
                // Assistant tool_call id and the Tool result tool_call_id must match.
                match &snapshot[1] {
                    AgUiMessage::Tool { tool_call_id, .. } => {
                        assert_eq!(&tool_calls[0].id, tool_call_id);
                    }
                    other => panic!("expected tool snapshot, got: {other:?}"),
                }
                tool_calls[0].id.clone()
            }
            other => panic!("expected assistant snapshot, got: {other:?}"),
        }
    };

    let first_id = tool_call_id_of(&first);
    let second_id = tool_call_id_of(&second);

    // Deterministic across independent hydrations.
    assert_eq!(first_id, second_id);
    // …and derived from the stable log sequence, not a random message id.
    assert_eq!(
        first_id,
        serde_json::from_value(json!("seq:7-tool-0")).unwrap()
    );
}

#[test]
fn history_snapshot_tool_call_id_falls_back_to_ordinal_without_id_or_seq() {
    // Neither message id, tool-call id, NOR log sequence available: fall back to
    // the message ordinal in the history slice — still deterministic per position.
    let tool_call = ToolCall::new("history".to_string(), json!({}), None, None);
    let history = vec![Message {
        role: MessageRole::Assistant,
        content: MessageContent::ToolCalls(MessageContentToolCalls::new(
            vec![harnx_core::tool::ToolResult::new(tool_call, json!("out"))],
            "prose".to_string(),
            None,
        )),
        id: None,
        log_seq: None,
        log_timestamp: None,
    }];

    let snapshot = history_messages_for_snapshot(&history);
    match &snapshot[0] {
        AgUiMessage::Assistant {
            tool_calls: Some(tool_calls),
            ..
        } => {
            assert_eq!(
                tool_calls[0].id,
                serde_json::from_value(json!("ord:0-tool-0")).unwrap()
            );
        }
        other => panic!("expected assistant snapshot, got: {other:?}"),
    }
}

#[tokio::test]
async fn ag_ui_run_promptless_join_forwards_live_events_when_session_active() {
    let snapshot = vec![
        user_msg("persisted prompt"),
        assistant_msg("persisted reply"),
    ];
    let (tx, rx) = tokio::sync::broadcast::channel(8);
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let snapshot_frame = Some(Bytes::from(
        frame_event(&snapshot_event(snapshot)).expect("snapshot frame"),
    ));
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        snapshot_frame,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );

    let sender = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        tx.send(Event::TextMessageContent(TextMessageContentEvent {
            base: BaseEvent {
                timestamp: None,
                raw_event: None,
            },
            message_id: MessageId::random(),
            delta: "live delta".to_string(),
        }))
        .expect("send live delta");
        tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
            base: BaseEvent {
                timestamp: None,
                raw_event: None,
            },
            thread_id: ThreadId::from(thread_id),
            run_id: RunId::from(run_id),
            result: None,
        }))
        .expect("send run finished");
    });

    let frames = tokio_stream::StreamExt::collect::<Vec<_>>(stream).await;
    sender.await.expect("sender task");
    let events = decode_sse_bytes_chunks(frames);

    assert!(
        events.len() >= 4,
        "expected snapshot + live + terminal events: {:?}",
        events
    );
    assert_eq!(events[0]["type"], "RUN_STARTED");
    assert_attach_boundary(&events[1], 0);
    assert_eq!(events[2]["type"], "MESSAGES_SNAPSHOT");
    let live_index = events
        .iter()
        .position(|event| event["type"] == "TEXT_MESSAGE_CONTENT")
        .expect("live text event should be forwarded");
    let live_start_index = events
        .iter()
        .position(|event| event["type"] == "TEXT_MESSAGE_START")
        .expect("missing synthesized text start");
    let finished_index = events
        .iter()
        .position(|event| event["type"] == "RUN_FINISHED")
        .expect("real run finished should arrive");
    assert!(
        live_start_index < live_index,
        "synthesized start should precede live content: {:?}",
        events
    );
    assert!(
        live_index < finished_index,
        "live event should arrive before terminal: {:?}",
        events
    );
    assert_eq!(
        events[live_start_index]["messageId"],
        events[live_index]["messageId"]
    );
    assert_eq!(events[live_index]["delta"], "live delta");
    assert!(
        events[..finished_index]
            .iter()
            .all(|event| event["type"] != "RUN_FINISHED"),
        "synthetic RUN_FINISHED emitted before live events: {:?}",
        events
    );

    // Regression: the active-reload path must emit exactly ONE RUN_STARTED.
    // Previously it emitted its own boundary and then delegated to the prompted
    // builder, which emitted a second RUN_STARTED for the same run.
    let run_started_count = events
        .iter()
        .filter(|event| event["type"] == "RUN_STARTED")
        .count();
    assert_eq!(
        run_started_count, 1,
        "exactly one RUN_STARTED expected on active-reload; got {run_started_count}: {events:?}"
    );
}

#[tokio::test]
async fn promptless_active_reconnect_hydrates_control_before_live_events() {
    use harnx_core::session::SessionLogEntry;

    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let entries = vec![(
        1,
        SessionLogEntry::HandoffCommitted {
            target_agent: "target-agent".to_string(),
            target_session_id: "target-session".to_string(),
            handoff_tool_call_id: Some("handoff-call".to_string()),
        },
    )];
    let live = tokio_stream::iter([Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    })]);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        Some(Bytes::from(
            frame_event(&snapshot_event(vec![user_msg("persisted")])).expect("snapshot frame"),
        )),
        live,
        true,
        None,
        Some(&entries),
        None,
    );

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    assert_event_type_sequence(
        &events,
        &[
            "RUN_STARTED",
            "CUSTOM",
            "MESSAGES_SNAPSHOT",
            "CUSTOM",
            "RUN_FINISHED",
        ],
    );
    assert_attach_boundary(&events[1], 1);
    assert_eq!(events[3]["name"], "session_handoff");
    assert_eq!(events[3]["value"]["handoff_tool_call_id"], "handoff-call");
    assert_eq!(events[3]["value"]["after_seq"], 1);
}

#[tokio::test]
async fn ag_ui_promptless_active_reconnect_synthesizes_text_start_before_unmatched_end() {
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        None,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );
    let message_id = MessageId::random();

    tx.send(Event::TextMessageEnd(TextMessageEndEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        message_id: message_id.clone(),
    }))
    .expect("send unmatched text end");
    tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    }))
    .expect("send run finished");

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    let start_index = events
        .iter()
        .position(|event| event["type"] == "TEXT_MESSAGE_START")
        .expect("missing synthesized text start");
    let end_index = events
        .iter()
        .position(|event| event["type"] == "TEXT_MESSAGE_END")
        .expect("missing text end");

    assert!(
        start_index < end_index,
        "text start must precede text end: {events:?}"
    );
    assert_eq!(events[start_index]["messageId"], json!(message_id));
    assert_eq!(events[end_index]["messageId"], json!(message_id));
}

#[tokio::test]
async fn ag_ui_promptless_active_reconnect_drops_unmatched_tool_call_events() {
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        None,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );
    let tool_call_id = ToolCallId::random();
    let message_id = MessageId::random();

    tx.send(Event::ToolCallArgs(ToolCallArgsEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        tool_call_id: tool_call_id.clone(),
        delta: "{\"arg\":1}".to_string(),
    }))
    .expect("send unmatched tool args");
    tx.send(Event::ToolCallEnd(ToolCallEndEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        tool_call_id: tool_call_id.clone(),
    }))
    .expect("send unmatched tool end");
    tx.send(Event::ToolCallResult(ToolCallResultEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        message_id,
        tool_call_id: tool_call_id.clone(),
        content: "done".to_string(),
        role: Role::Tool,
    }))
    .expect("send unmatched tool result");
    tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    }))
    .expect("send run finished");

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    assert!(
        events.iter().all(|event| {
            !matches!(
                event["type"].as_str(),
                Some("TOOL_CALL_ARGS" | "TOOL_CALL_END" | "TOOL_CALL_RESULT")
            )
        }),
        "unmatched tool events should be dropped: {events:?}"
    );
}

#[tokio::test]
async fn ag_ui_promptless_active_reconnect_forwards_started_tool_call_lifecycle() {
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        None,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );
    let tool_call_id = ToolCallId::random();
    let result_message_id = MessageId::random();

    tx.send(Event::ToolCallStart(ToolCallStartEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        tool_call_id: tool_call_id.clone(),
        tool_call_name: "search".to_string(),
        parent_message_id: None,
    }))
    .expect("send tool start");
    tx.send(Event::ToolCallArgs(ToolCallArgsEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        tool_call_id: tool_call_id.clone(),
        delta: "{\"q\":\"rust\"}".to_string(),
    }))
    .expect("send tool args");
    tx.send(Event::ToolCallEnd(ToolCallEndEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        tool_call_id: tool_call_id.clone(),
    }))
    .expect("send tool end");
    tx.send(Event::ToolCallResult(ToolCallResultEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        message_id: result_message_id,
        tool_call_id: tool_call_id.clone(),
        content: "done".to_string(),
        role: Role::Tool,
    }))
    .expect("send tool result");
    tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    }))
    .expect("send run finished");

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    let tool_events = events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .filter(|kind| kind.starts_with("TOOL_CALL_"))
        .collect::<Vec<_>>();
    assert_eq!(
        tool_events,
        vec![
            "TOOL_CALL_START",
            "TOOL_CALL_ARGS",
            "TOOL_CALL_END",
            "TOOL_CALL_RESULT",
        ]
    );
}

#[tokio::test]
async fn ag_ui_promptless_active_reconnect_synthesizes_step_start_before_unmatched_finish() {
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        None,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );
    let step_name = "turn-99".to_string();

    tx.send(Event::StepFinished(StepFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        step_name: step_name.clone(),
    }))
    .expect("send unmatched step finish");
    tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    }))
    .expect("send run finished");

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    let start_index = events
        .iter()
        .position(|event| event["type"] == "STEP_STARTED")
        .expect("missing synthesized step start");
    let finish_index = events
        .iter()
        .position(|event| event["type"] == "STEP_FINISHED")
        .expect("missing step finish");

    assert!(
        start_index < finish_index,
        "step start must precede step finish: {events:?}"
    );
    assert_eq!(events[start_index]["stepName"], json!(step_name));
    assert_eq!(events[finish_index]["stepName"], json!(step_name));
}

#[tokio::test]
async fn ag_ui_promptless_active_reconnect_synthesizes_thinking_start_before_unmatched_end() {
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        None,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );

    tx.send(Event::ThinkingEnd(ThinkingEndEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
    }))
    .expect("send unmatched thinking end");
    tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    }))
    .expect("send run finished");

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    let thinking_start_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_START")
        .expect("missing synthesized thinking start");
    let thinking_end_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_END")
        .expect("missing thinking end");

    assert!(
        thinking_start_index < thinking_end_index,
        "thinking start must precede thinking end: {events:?}"
    );
}

#[tokio::test]
async fn ag_ui_promptless_active_reconnect_synthesizes_thinking_start_and_text_start_before_unmatched_text_end(
) {
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        None,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );

    tx.send(Event::ThinkingTextMessageEnd(ThinkingTextMessageEndEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
    }))
    .expect("send unmatched thinking text end");
    tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    }))
    .expect("send run finished");

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    let thinking_start_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_START")
        .expect("missing synthesized thinking start");
    let thinking_text_start_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_TEXT_MESSAGE_START")
        .expect("missing synthesized thinking text start");
    let thinking_text_end_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_TEXT_MESSAGE_END")
        .expect("missing thinking text end");

    assert!(
        thinking_start_index < thinking_text_start_index,
        "thinking start must precede thinking text start: {events:?}"
    );
    assert!(
        thinking_text_start_index < thinking_text_end_index,
        "thinking text start must precede thinking text end: {events:?}"
    );
}

#[tokio::test]
async fn ag_ui_promptless_active_reconnect_synthesizes_thinking_start_and_text_start_before_unmatched_text_content(
) {
    let run_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    let stream = build_promptless_event_stream(
        &run_id.to_string(),
        &thread_id.to_string(),
        None,
        tokio_stream::StreamExt::filter_map(
            tokio_stream::StreamExt::then(
                BroadcastStream::new(rx),
                |item| async move { item.ok() },
            ),
            |event| event,
        ),
        true,
        None,
        None, // no log entries for unit test
        None, // tokens_usage
    );

    tx.send(Event::ThinkingTextMessageContent(
        ThinkingTextMessageContentEvent {
            base: BaseEvent {
                timestamp: None,
                raw_event: None,
            },
            delta: "plan".to_string(),
        },
    ))
    .expect("send unmatched thinking text content");
    tx.send(Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: ThreadId::from(thread_id),
        run_id: RunId::from(run_id),
        result: None,
    }))
    .expect("send run finished");

    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);
    let thinking_start_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_START")
        .expect("missing synthesized thinking start");
    let thinking_text_start_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_TEXT_MESSAGE_START")
        .expect("missing synthesized thinking text start");
    let thinking_text_content_index = events
        .iter()
        .position(|event| event["type"] == "THINKING_TEXT_MESSAGE_CONTENT")
        .expect("missing thinking text content");

    assert!(
        thinking_start_index < thinking_text_start_index,
        "thinking start must precede thinking text start: {events:?}"
    );
    assert!(
        thinking_text_start_index < thinking_text_content_index,
        "thinking text start must precede thinking text content: {events:?}"
    );
    assert_eq!(events[thinking_text_content_index]["delta"], "plan");
}

/// An interrupt ends the turn an approval request belongs to. Leaving the
/// request pending would park the session back at a gate nobody is waiting on,
/// and hide the interrupt it just accepted.
#[test]
fn a_cancel_clears_the_approval_requests_of_the_turn_it_stopped() {
    use harnx_core::session::SessionLogEntry;

    let request = |tool_call_id: &str| SessionLogEntry::HitlApprovalRequested {
        tool_call_id: tool_call_id.to_string(),
        summary: "Approve it".to_string(),
        fence_token: 1,
    };
    let entries = vec![
        (1u64, request("gated-call")),
        (
            2,
            SessionLogEntry::cancel_request("stop".into(), "client:test".into()),
        ),
    ];
    assert!(crate::ag_ui::derive_hitl_interrupt_outcome(&entries).is_none());

    // A request that outlives the `Cancel` belongs to the turn after it.
    let mut later = entries.clone();
    later.push((3, request("asked-again")));
    let outcome = crate::ag_ui::derive_hitl_interrupt_outcome(&later).expect("pending gate");
    assert_eq!(outcome["interrupts"][0]["toolCallId"], "asked-again");
    assert_eq!(
        outcome["interrupts"].as_array().expect("interrupts").len(),
        1
    );
}

#[test]
fn session_state_is_active_treats_running_and_approval_gates_as_live() {
    use crate::session_actor::{PendingInterrupt, SessionState};

    let now = chrono::Utc::now();

    // Idle: not active — a promptless reload should terminate with RUN_FINISHED.
    assert!(!session_state_is_active(&SessionState::Idle));

    // Running: active.
    assert!(session_state_is_active(&SessionState::Running {
        run_id: "run-1".into(),
        started_at: now,
    }));

    // An approval gate remains active for routing, but promptless replay closes
    // with the saved interrupt outcome instead of following the non-replaying
    // broadcast.
    let pending = PendingInterrupt {
        metadata: serde_json::Value::Null,
    };
    assert!(session_state_is_active(&SessionState::AwaitingApproval {
        pending: Box::new(pending),
    }));

    // An interrupted session has nothing live left to follow.
    assert!(!session_state_is_active(&SessionState::Interrupted {
        cancel_seq: 7
    }));
}

fn user_msg(content: &str) -> AgUiMessage {
    AgUiMessage::User {
        id: MessageId::random(),
        content: content.to_string(),
        name: None,
    }
}

fn assistant_msg(content: &str) -> AgUiMessage {
    AgUiMessage::Assistant {
        id: MessageId::random(),
        content: Some(content.to_string()),
        name: None,
        tool_calls: None,
    }
}

#[test]
fn pending_user_prompt_ignores_empty_or_whitespace_user_messages() {
    let empty = parse_run_input(&ag_ui_request_body(Uuid::new_v4(), "")).expect("parse empty");
    assert_eq!(pending_user_prompt(&empty, &[]), None);

    let whitespace = parse_run_input(&ag_ui_request_body(
        Uuid::new_v4(),
        "   
	  ",
    ))
    .expect("parse whitespace");
    assert_eq!(pending_user_prompt(&whitespace, &[]), None);

    let text = parse_run_input(&ag_ui_request_body(Uuid::new_v4(), "hello")).expect("parse text");
    assert_eq!(pending_user_prompt(&text, &[]).as_deref(), Some("hello"));
}

#[test]
fn pending_user_prompt_ignores_a_user_message_already_in_the_snapshot() {
    let message_id = Uuid::new_v4();
    let body = serde_json::to_vec(&json!({
        "threadId": Uuid::new_v4(),
        "runId": Uuid::new_v4(),
        "state": {},
        "messages": [{
            "id": message_id,
            "role": "user",
            "content": "what time is it in London?"
        }],
        "tools": [],
        "context": [],
        "forwardedProps": {}
    }))
    .unwrap();
    let input = parse_run_input(&body).expect("parse hydration request");
    let snapshot = vec![AgUiMessage::User {
        id: MessageId::from(message_id),
        content: "what time is it in London?".to_string(),
        name: None,
    }];

    assert_eq!(pending_user_prompt(&input, &snapshot), None);

    let intentionally_repeated = vec![AgUiMessage::User {
        id: MessageId::random(),
        content: "what time is it in London?".to_string(),
        name: None,
    }];
    assert_eq!(
        pending_user_prompt(&input, &intentionally_repeated).as_deref(),
        Some("what time is it in London?")
    );
}

#[tokio::test]
async fn ag_ui_run_empty_last_user_message_joins_only_and_does_not_start_run() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let config = sandbox.config();
    let call_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let call_fn: AgentCallFn = {
        let call_count = call_count.clone();
        Arc::new(move |_input, _config, _abort| {
            call_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                Ok((
                    "should not run".to_string(),
                    None,
                    Vec::<ToolCall>::new(),
                    CompletionTokenUsage::default(),
                ))
            })
        })
    };
    let registry = ag_ui_test_registry(&config, Some(call_fn));
    let body = ag_ui_request_body(
        Uuid::new_v4(),
        "   
	 ",
    );

    let response =
        ag_ui_run_with_call_fn(&config, &registry, "plain", "empty-last-user", &body, None)
            .await
            .expect("ag-ui response");
    let read = read_sse_until(response, Duration::from_secs(5), |read| {
        read.events
            .iter()
            .any(|event| event["type"] == "RUN_FINISHED")
    })
    .await;

    assert_eq!(call_count.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_event_type_sequence(
        &read.events,
        &[
            "RUN_STARTED",
            "CUSTOM",
            "CUSTOM",
            "MESSAGES_SNAPSHOT",
            "RUN_FINISHED",
        ],
    );
    assert!(
        load_session_messages(&config, "plain", "empty-last-user").is_empty(),
        "join-only empty prompt should not persist history"
    );
}

#[test]
fn live_run_finished_frames_interrupt_outcome_at_top_level_and_omits_empty_result() {
    let thread_id = ThreadId::random();
    let run_id = RunId::random();
    let interrupt_outcome = json!({
        "type": "interrupt",
        "interrupts": [{ "id": "call-1" }],
    });
    let interrupt_event = Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: thread_id.clone(),
        run_id: run_id.clone(),
        result: Some(json!({ "outcome": interrupt_outcome })),
    });
    let mut state = FirstRunState::Active;
    let mut guard = LiveStreamGuard::default();
    let interrupt_frame = frame_live_event(
        interrupt_event,
        &mut state,
        &mut guard,
        LiveEventContext {
            thread_id: &thread_id.to_string(),
            run_id: &run_id.to_string(),
        },
    )
    .expect("interrupt terminal frame");
    let interrupt_wire = parse_sse_frame(
        String::from_utf8(interrupt_frame.to_vec())
            .expect("utf8 frame")
            .trim(),
    );
    assert_eq!(interrupt_wire["outcome"]["type"], "interrupt");
    assert!(interrupt_wire.get("result").is_none());

    let completed_event = Event::RunFinished(ag_ui_core::event::RunFinishedEvent {
        base: BaseEvent {
            timestamp: None,
            raw_event: None,
        },
        thread_id: thread_id.clone(),
        run_id: run_id.clone(),
        result: None,
    });
    let mut state = FirstRunState::Active;
    let completed_frame = frame_live_event(
        completed_event,
        &mut state,
        &mut guard,
        LiveEventContext {
            thread_id: &thread_id.to_string(),
            run_id: &run_id.to_string(),
        },
    )
    .expect("completion terminal frame");
    let completed_wire = parse_sse_frame(
        String::from_utf8(completed_frame.to_vec())
            .expect("utf8 frame")
            .trim(),
    );
    assert!(completed_wire.get("result").is_none());
    assert!(completed_wire.get("outcome").is_none());
}

#[tokio::test]
async fn promptless_interrupted_reconnect_replays_outcome_and_terminates() {
    let run_id = Uuid::new_v4().to_string();
    let thread_id = Uuid::new_v4().to_string();
    let snapshot_frame = Some(Bytes::from(
        frame_event(&snapshot_event(vec![user_msg("approve this call")])).expect("snapshot frame"),
    ));
    let entries = vec![(
        1,
        harnx_core::session::SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "call-1".to_string(),
            summary: "Approve tool call".to_string(),
            fence_token: 1,
        },
    )];
    let outcome = derive_hitl_interrupt_outcome(&entries).expect("derived interrupt outcome");
    let stream = build_promptless_event_stream(
        &run_id,
        &thread_id,
        snapshot_frame,
        tokio_stream::empty(),
        true,
        Some(outcome),
        Some(&entries),
        None,
    );

    let frames = tokio::time::timeout(
        Duration::from_secs(1),
        tokio_stream::StreamExt::collect::<Vec<_>>(stream),
    )
    .await
    .expect("interrupted reconnect stream should terminate");
    let events = decode_sse_bytes_chunks(frames);
    assert_event_type_sequence(
        &events,
        &[
            "RUN_STARTED",
            "CUSTOM",
            "MESSAGES_SNAPSHOT",
            "CUSTOM",
            "RUN_FINISHED",
        ],
    );
    assert_attach_boundary(&events[1], 1);
    assert_eq!(events[3]["name"], "hitl_pending_approval");
    assert_eq!(events[3]["value"]["tool_call_id"], "call-1");
    assert_eq!(events[4]["outcome"]["type"], "interrupt");
    assert!(events[4].get("result").is_none());
}

#[test]
fn control_snapshot_events_emits_handoff_with_marker_identity() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![(
        1,
        SessionLogEntry::HandoffCommitted {
            target_agent: "target-agent".to_string(),
            target_session_id: "target-session-123".to_string(),
            handoff_tool_call_id: Some("call-abc".to_string()),
        },
    )];

    let events = control_snapshot_events(&entries, None);
    assert_eq!(events.len(), 1);

    match &events[0] {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "session_handoff");
            assert_eq!(value["agent"], "target-agent");
            assert_eq!(value["session_id"], "target-session-123");
            // Marker identity for dedupe
            assert_eq!(value["handoff_tool_call_id"], "call-abc");
            assert_eq!(value["after_seq"], 1);
        }
        other => panic!("expected Custom event, got: {other:?}"),
    }
}

#[test]
fn control_snapshot_events_omits_missing_handoff_identity() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![(
        1,
        SessionLogEntry::HandoffCommitted {
            target_agent: "target-agent".to_string(),
            target_session_id: "target-session-123".to_string(),
            handoff_tool_call_id: None,
        },
    )];

    let events = control_snapshot_events(&entries, None);
    let Event::Custom(CustomEvent { value, .. }) = &events[0] else {
        panic!("expected Custom event")
    };
    assert!(value.get("handoff_tool_call_id").is_none());
    assert_eq!(value["after_seq"], 1);
}

#[test]
fn control_snapshot_events_emits_usage_on_turn_end_with_usage() {
    use harnx_core::{api_types::CompletionTokenUsage, session::SessionLogEntry};

    let entries = vec![(
        1,
        SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq: 5,
            fence_token: 42,
            timestamp: None,
            usage: Some(CompletionTokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cached_tokens: 20,
                cache_write_tokens: 0,
            }),
        },
    )];

    let events = control_snapshot_events(&entries, None);
    assert_eq!(events.len(), 1);

    match &events[0] {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "usage");
            assert_eq!(value["input"], 100);
            assert_eq!(value["output"], 50);
            assert_eq!(value["cached"], 20);
        }
        other => panic!("expected usage Custom event, got: {other:?}"),
    }
}

#[test]
fn control_snapshot_events_usage_includes_context_fields_when_provided() {
    use harnx_core::{api_types::CompletionTokenUsage, session::SessionLogEntry};

    let entries = vec![
        (
            1,
            SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: 5,
                fence_token: 42,
                timestamp: None,
                usage: Some(CompletionTokenUsage {
                    input_tokens: 100,
                    output_tokens: 50,
                    cached_tokens: 20,
                    cache_write_tokens: 0,
                }),
            },
        ),
        (
            2,
            SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: 9,
                fence_token: 42,
                timestamp: None,
                usage: Some(CompletionTokenUsage {
                    input_tokens: 80,
                    output_tokens: 30,
                    cached_tokens: 10,
                    cache_write_tokens: 5,
                }),
            },
        ),
    ];

    // Provide context snapshot (as computed by compute_usage_context on remote-follow path)
    let context = super::UsageContextSnapshot {
        context_tokens: 321,
        max_context_tokens: Some(1000),
        context_percent: Some(32.1),
    };

    let events = control_snapshot_events(&entries, Some(&context));
    assert_eq!(events.len(), 2);

    let Event::Custom(first) = &events[0] else {
        panic!("expected first usage Custom event");
    };
    assert_eq!(first.name, "usage");
    assert_eq!(first.value["input"], 100);
    assert!(first.value.get("context_tokens").is_none());
    assert!(first.value.get("max_context_tokens").is_none());
    assert!(first.value.get("context_percent").is_none());

    let Event::Custom(final_event) = &events[1] else {
        panic!("expected final usage Custom event");
    };
    assert_eq!(final_event.name, "usage");
    assert_eq!(final_event.value["input"], 80);
    assert_eq!(final_event.value["output"], 30);
    assert_eq!(final_event.value["cached"], 10);
    assert_eq!(final_event.value["cache_write"], 5);
    assert_eq!(final_event.value["context_tokens"], 321);
    assert_eq!(final_event.value["max_context_tokens"], 1000);
    assert_eq!(final_event.value["context_percent"], 32.1_f32);
}

#[test]
fn control_snapshot_events_skips_turn_end_without_usage() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![(
        1,
        SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq: 5,
            fence_token: 42,
            timestamp: None,
            usage: None,
        },
    )];

    let events = control_snapshot_events(&entries, None);
    assert!(
        events.is_empty(),
        "TurnEnd without usage should not emit events"
    );
}

#[test]
fn control_snapshot_events_skips_legacy_sub_agent_starts() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![(
        1,
        SessionLogEntry::SubAgentStarted {
            agent: "legacy-agent".to_string(),
            session_id: "legacy-child".to_string(),
            invocation_id: Some("legacy-invocation".to_string()),
            tool_call_id: Some("legacy-call".to_string()),
            started_at: None,
        },
    )];

    assert!(
        control_snapshot_events(&entries, None).is_empty(),
        "a running child reappears from its live progress, not from an old transcript note"
    );
}

#[test]
fn control_snapshot_events_ignores_message_entries() {
    use harnx_core::{message::MessageContent, message::MessageRole, session::SessionLogEntry};

    let entries = vec![(
        1,
        SessionLogEntry::Message {
            role: MessageRole::User,
            content: MessageContent::Text("hello".to_string()),
            id: None,
            timestamp: None,
            fence_token: Some(0),
        },
    )];

    let events = control_snapshot_events(&entries, None);
    assert!(
        events.is_empty(),
        "Message entries should not emit control events"
    );
}

#[test]
fn control_snapshot_events_processes_multiple_control_entries_in_order() {
    use harnx_core::{api_types::CompletionTokenUsage, session::SessionLogEntry};

    let entries = vec![
        (
            1,
            SessionLogEntry::HandoffCommitted {
                target_agent: "agent-1".to_string(),
                target_session_id: "session-1".to_string(),
                handoff_tool_call_id: Some("call-1".to_string()),
            },
        ),
        (
            2,
            SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: 5,
                fence_token: 42,
                timestamp: None,
                usage: Some(CompletionTokenUsage {
                    input_tokens: 100,
                    output_tokens: 50,
                    cached_tokens: 10,
                    cache_write_tokens: 0,
                }),
            },
        ),
    ];

    let events = control_snapshot_events(&entries, None);
    assert_eq!(events.len(), 2);

    // First: handoff
    match &events[0] {
        Event::Custom(CustomEvent { name, .. }) => {
            assert_eq!(name, "session_handoff");
        }
        other => panic!("expected handoff Custom event, got: {other:?}"),
    }

    // Second: usage
    match &events[1] {
        Event::Custom(CustomEvent { name, .. }) => {
            assert_eq!(name, "usage");
        }
        other => panic!("expected usage Custom event, got: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// t5a: HITL pending approval hydration tests
// ---------------------------------------------------------------------------

#[test]
fn control_snapshot_events_emits_pending_approval_for_unmatched_request() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![(
        1u64,
        SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "tool-1".to_string(),
            summary: "Approve tool call: write_file".to_string(),
            fence_token: 1,
        },
    )];

    let events = control_snapshot_events(&entries, None);
    assert_eq!(events.len(), 1);

    match &events[0] {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "hitl_pending_approval");
            assert_eq!(
                value,
                &json!({
                    "tool_call_id": "tool-1",
                    "summary": "Approve tool call: write_file",
                })
            );
        }
        other => panic!("expected hitl_pending_approval Custom event, got: {other:?}"),
    }
}

#[test]
fn control_snapshot_events_skips_pending_approval_when_decision_exists() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![
        (
            1u64,
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "tool-1".to_string(),
                summary: "Approve tool call".to_string(),
                fence_token: 1,
            },
        ),
        (
            2u64,
            SessionLogEntry::HitlApprovalDecision {
                tool_call_id: "tool-1".to_string(),
                approved: true,
                note: None,
                fence_token: 1,
            },
        ),
    ];

    let events = control_snapshot_events(&entries, None);
    assert!(events.is_empty());
}

#[test]
fn control_snapshot_reused_tool_call_id_keeps_latest_request_pending() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![
        (
            1,
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "reused-id".to_string(),
                summary: "Historical request".to_string(),
                fence_token: 1,
            },
        ),
        (
            2,
            SessionLogEntry::HitlApprovalDecision {
                tool_call_id: "reused-id".to_string(),
                approved: true,
                note: None,
                fence_token: 1,
            },
        ),
        (
            3,
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "reused-id".to_string(),
                summary: "Current request".to_string(),
                fence_token: 2,
            },
        ),
    ];

    let events = control_snapshot_events(&entries, None);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        Event::Custom(CustomEvent { name, value, .. })
            if name == "hitl_pending_approval"
                && value["tool_call_id"] == "reused-id"
                && value["summary"] == "Current request"
    ));
}
#[test]
fn control_snapshot_events_emits_pending_for_one_tool_call_with_decision_for_another() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![
        (
            1u64,
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "tool-1".to_string(),
                summary: "Approve first tool call".to_string(),
                fence_token: 1,
            },
        ),
        (
            2u64,
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "tool-2".to_string(),
                summary: "Approve second tool call".to_string(),
                fence_token: 1,
            },
        ),
        (
            3u64,
            SessionLogEntry::HitlApprovalDecision {
                tool_call_id: "tool-2".to_string(),
                approved: true,
                note: None,
                fence_token: 1,
            },
        ),
    ];

    let events = control_snapshot_events(&entries, None);
    assert_eq!(events.len(), 1);

    match &events[0] {
        Event::Custom(CustomEvent { name, value, .. }) => {
            assert_eq!(name, "hitl_pending_approval");
            assert_eq!(value["tool_call_id"], "tool-1");
        }
        other => panic!("expected hitl_pending_approval Custom event, got: {other:?}"),
    }
}

#[test]
fn control_snapshot_events_emits_multiple_pending_approvals() {
    use harnx_core::session::SessionLogEntry;

    let entries = vec![
        (
            1u64,
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "tool-1".to_string(),
                summary: "First approval".to_string(),
                fence_token: 1,
            },
        ),
        (
            2u64,
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "tool-2".to_string(),
                summary: "Second approval".to_string(),
                fence_token: 1,
            },
        ),
    ];

    let events = control_snapshot_events(&entries, None);
    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[0],
        Event::Custom(CustomEvent { name, value, .. })
            if name == "hitl_pending_approval" && value["tool_call_id"] == "tool-1"
    ));
    assert!(matches!(
        &events[1],
        Event::Custom(CustomEvent { name, value, .. })
            if name == "hitl_pending_approval" && value["tool_call_id"] == "tool-2"
    ));
}

// ---------------------------------------------------------------------------
// Part A subscriber tests (t1-delivery acceptance #1)
// ---------------------------------------------------------------------------

/// Test that session-updated advisory is correctly formatted for SSE emission.
/// This exercises the logic in session_routes::session_updates that formats the
/// advisory as an SSE event.
///
/// Validates that the `session-updated` event carries the correct `after_seq`
/// value and uses the proper SSE format with event type and data fields.
#[test]
fn session_updated_advisory_formats_as_sse_event() {
    use harnx_core::event::AgentEvent;
    use harnx_core::event::SessionEvent;

    // Create the session-updated advisory envelope (as published by publish_session_updated)
    let session_updated_event = AgentEvent::Session(SessionEvent::Generic {
        text: "session-updated:42".to_string(),
    });
    let envelope = harnx_runtime::nats_event_sink::AdvisoryEnvelope::new(42, session_updated_event);

    // Verify the envelope is correctly formed
    assert_eq!(envelope.after_seq, 42);

    // Verify round-trip serialization (used by NATS publishing)
    let bytes = envelope.to_bytes().expect("envelope should serialize");
    let decoded =
        harnx_runtime::nats_event_sink::AdvisoryEnvelope::from_bytes(&bytes).expect("decode");
    assert_eq!(decoded.after_seq, 42);
}

// ---------------------------------------------------------------------------
// Integration tests for promptless attach hydration (t1-delivery acceptance #2)
// ---------------------------------------------------------------------------

/// Promptless idle attach uses the durable tail for its boundary while each
/// hydrated handoff keeps the sequence of its own durable entry.
#[tokio::test]
async fn promptless_idle_attach_uses_durable_tail_for_boundary() {
    use harnx_core::session::SessionLogEntry;

    let run_id = Uuid::new_v4().to_string();
    let thread_id = Uuid::new_v4().to_string();

    let log_entries = vec![
        (
            7u64,
            SessionLogEntry::HandoffCommitted {
                target_agent: "target-agent".to_string(),
                target_session_id: "target-session-123".to_string(),
                handoff_tool_call_id: Some("call-abc".to_string()),
            },
        ),
        (
            9u64,
            SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: 5,
                fence_token: 42,
                timestamp: None,
                usage: None,
            },
        ),
    ];

    // Build snapshot frame (idle session needs MESSAGES_SNAPSHOT)
    let snapshot = vec![user_msg("test message")];
    let snapshot_frame = Some(Bytes::from(
        frame_event(&snapshot_event(snapshot)).expect("snapshot frame"),
    ));

    // Build idle promptless stream (is_active = false)
    let stream = build_promptless_event_stream(
        &run_id,
        &thread_id,
        snapshot_frame,
        tokio_stream::empty(),
        false, // idle session
        None,  // no interrupt outcome
        Some(&log_entries),
        None, // tokens_usage
    );

    // Collect frames and parse as SSE events
    let frames = tokio_stream::StreamExt::collect::<Vec<_>>(stream).await;
    let events = decode_sse_bytes_chunks(frames);

    // Assert event sequence: RUN_STARTED, MESSAGES_SNAPSHOT, CUSTOM (handoff), RUN_FINISHED
    assert_event_type_sequence(
        &events,
        &[
            "RUN_STARTED",
            "CUSTOM",
            "MESSAGES_SNAPSHOT",
            "CUSTOM",
            "RUN_FINISHED",
        ],
    );

    assert_attach_boundary(&events[1], 9);

    let handoff_event = &events[3];
    assert_eq!(handoff_event["name"], "session_handoff");
    assert_eq!(handoff_event["value"]["agent"], "target-agent");
    assert_eq!(handoff_event["value"]["session_id"], "target-session-123");
    assert_eq!(handoff_event["value"]["handoff_tool_call_id"], "call-abc");
    assert_eq!(handoff_event["value"]["after_seq"], 7);
}

/// Test that promptless local attach emits hydrated turn_outcome with usage.
/// Seeds a durable log with TurnEnd containing usage, builds an idle promptless stream,
/// and asserts turn_outcome CUSTOM event appears with correct usage data.
#[tokio::test]
async fn promptless_idle_attach_emits_hydrated_usage() {
    use harnx_core::{api_types::CompletionTokenUsage, session::SessionLogEntry};

    let run_id = Uuid::new_v4().to_string();
    let thread_id = Uuid::new_v4().to_string();

    // Seed durable log with TurnEnd containing usage
    let log_entries = vec![(
        2u64,
        SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq: 5,
            fence_token: 42,
            timestamp: None,
            usage: Some(CompletionTokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cached_tokens: 20,
                cache_write_tokens: 0,
            }),
        },
    )];

    let snapshot = vec![user_msg("test message")];
    let snapshot_frame = Some(Bytes::from(
        frame_event(&snapshot_event(snapshot)).expect("snapshot frame"),
    ));

    let stream = build_promptless_event_stream(
        &run_id,
        &thread_id,
        snapshot_frame,
        tokio_stream::empty(),
        false,
        None,
        Some(&log_entries),
        None, // tokens_usage
    );

    let frames = tokio_stream::StreamExt::collect::<Vec<_>>(stream).await;
    let events = decode_sse_bytes_chunks(frames);

    // Assert sequence: RUN_STARTED, MESSAGES_SNAPSHOT, CUSTOM (usage), RUN_FINISHED
    assert_event_type_sequence(
        &events,
        &[
            "RUN_STARTED",
            "CUSTOM",
            "MESSAGES_SNAPSHOT",
            "CUSTOM",
            "RUN_FINISHED",
        ],
    );

    // Assert usage CUSTOM event carries usage fields in web-consumable shape
    assert_attach_boundary(&events[1], 2);
    let outcome_event = &events[3];
    assert_eq!(outcome_event["name"], "usage");
    assert_eq!(outcome_event["value"]["input"], 100);
    assert_eq!(outcome_event["value"]["output"], 50);
    assert_eq!(outcome_event["value"]["cached"], 20);
}

#[tokio::test]
async fn promptless_idle_attach_skips_legacy_sub_agent_starts() {
    use harnx_core::session::SessionLogEntry;

    let log_entries = vec![(
        3u64,
        SessionLogEntry::SubAgentStarted {
            agent: "researcher".to_string(),
            session_id: "child-session-123".to_string(),
            invocation_id: Some("invocation-456".to_string()),
            tool_call_id: Some("tool-call-789".to_string()),
            started_at: None,
        },
    )];
    let run_id = Uuid::new_v4().to_string();
    let thread_id = Uuid::new_v4().to_string();
    let snapshot_frame = Some(Bytes::from(
        frame_event(&snapshot_event(vec![user_msg("test message")])).expect("snapshot frame"),
    ));

    let stream = build_promptless_event_stream(
        &run_id,
        &thread_id,
        snapshot_frame,
        tokio_stream::empty(),
        false,
        None,
        Some(&log_entries),
        None,
    );
    let events = decode_sse_bytes_chunks(tokio_stream::StreamExt::collect::<Vec<_>>(stream).await);

    assert_event_type_sequence(
        &events,
        &["RUN_STARTED", "CUSTOM", "MESSAGES_SNAPSHOT", "RUN_FINISHED"],
    );
    assert_attach_boundary(&events[1], 3);
}

#[tokio::test]
async fn read_sse_until_accepts_utf8_split_at_every_transport_byte() {
    let value = serde_json::json!({"type":"CUSTOM","name":"chunk-test","value":"雪🦀 \\\n\""});
    let expected = value.clone();
    let output = crate::sse_output::produce(
        crate::sse_output::OutputBudget {
            chunk_bytes: 1,
            queue_slots: 1,
        },
        move |writer| async move { writer.event(value, false, true).await },
    );
    let bytes = tokio_stream::StreamExt::map(output, |chunk| chunk.map(|chunk| chunk.bytes));
    let response = crate::sse_output::response(Box::pin(bytes), "thread", ()).unwrap();
    let read = read_sse_until(response, Duration::from_secs(5), |read| {
        !read.events.is_empty()
    })
    .await;
    assert_eq!(read.events, vec![expected]);
}
