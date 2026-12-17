mod interaction;

use crate::{replay_entries_to_sink, replay_entries_to_sink_with_decls};
use harnx_core::event::{
    AgentEvent, AgentEventSink, ContentBlock, ModelEvent, NoticeEvent, SessionEvent, ToolEvent,
    ToolKind, UserEvent,
};
use harnx_core::message::{ImageUrl, MessageContent, MessageContentPart, MessageRole};
use harnx_core::session::{SessionLogEntry, ToolOutput};
use harnx_core::session_reconstruct::apply_log_mutations_nats;
use harnx_core::tool::{ToolCall, ToolDeclaration};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct RecordingSink(Mutex<Vec<AgentEvent>>);

impl AgentEventSink for RecordingSink {
    fn emit(&self, event: AgentEvent) {
        self.0.lock().unwrap().push(event);
    }
}

fn assert_replay(entries: &[(u64, SessionLogEntry)], expected: Vec<AgentEvent>) {
    let sink = Arc::new(RecordingSink::default());
    replay_entries_to_sink(entries, sink.clone());
    assert_eq!(
        serde_json::to_value(&*sink.0.lock().unwrap()).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

fn message(role: MessageRole, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

fn user_event(text: &str) -> AgentEvent {
    AgentEvent::User(UserEvent::Message {
        content: text.into(),
    })
}

fn final_event(text: &str) -> AgentEvent {
    AgentEvent::Model(ModelEvent::Final {
        output: text.into(),
        usage: Default::default(),
    })
}

fn seq_event(seq: usize) -> AgentEvent {
    AgentEvent::Session(SessionEvent::LogSeqAssigned { seq })
}

#[test]
fn replay_emits_messages_and_tool_events_in_order() {
    let entries = vec![
        (10, message(MessageRole::User, "read README.md")),
        (
            42,
            SessionLogEntry::ToolCalls {
                text: "reading file".into(),
                thought: Some("not part of the existing text mapping".into()),
                calls: vec![ToolCall::new(
                    "read".into(),
                    json!({"path": "README.md"}),
                    Some("read-call".into()),
                    None,
                )],
                timestamp: None,
                fence_token: Some(7),
            },
        ),
        (
            43,
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some("read-call".into()),
                    name: "read".into(),
                    output: json!({"text": "# Harnx\n"}),
                    markdown: Some("# Harnx".into()),
                    content: vec![],
                    switch_agent: None,
                    coalesce_key: None,
                }],
                timestamp: None,
            },
        ),
        (99, message(MessageRole::Assistant, "done")),
    ];

    assert_replay(
        &entries,
        vec![
            user_event("read README.md"),
            seq_event(0),
            AgentEvent::Tool(ToolEvent::Started {
                id: "read-call".into(),
                name: "read".into(),
                kind: ToolKind::Other,
                markdown: None,
                input: json!({"path": "README.md"}),
                locations: vec![],
                coalesce_key: None,
            }),
            AgentEvent::Model(ModelEvent::MessageChunk {
                blocks: vec![ContentBlock::Text("reading file".into())],
            }),
            seq_event(1),
            AgentEvent::Tool(ToolEvent::Completed {
                id: "read-call".into(),
                output: json!({"text": "# Harnx\n"}),
                markdown: Some("# Harnx".into()),
            }),
            final_event("done"),
            seq_event(3),
        ],
    );
}

#[test]
fn replay_with_declarations_renders_tool_call_and_result_templates() {
    let call = ToolCall::new(
        "read".into(),
        json!({"path": "README.md"}),
        Some("read-call".into()),
        None,
    );
    let entries = vec![
        (
            1,
            SessionLogEntry::ToolCalls {
                text: String::new(),
                thought: None,
                calls: vec![call],
                timestamp: None,
                fence_token: None,
            },
        ),
        (
            2,
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some("read-call".into()),
                    name: "read".into(),
                    output: json!({"text": "# Harnx"}),
                    markdown: None,
                    content: vec![],
                    switch_agent: None,
                    coalesce_key: None,
                }],
                timestamp: None,
            },
        ),
    ];
    let declaration = ToolDeclaration {
        coalesce: None,
        prompt: None,
        name: "read".into(),
        description: String::new(),
        parameters: Default::default(),
        mcp_tool_name: Some("read".into()),
        mcp_server_name: None,
        call_template: Some("{{ args.path }}".into()),
        result_template: Some("Result: {{ result.text }}".into()),
        idempotent_hint: None,
        read_only_hint: None,
        kind: None,
    };
    let decl_map = HashMap::from([(declaration.name.clone(), declaration)]);
    let sink = Arc::new(RecordingSink::default());

    replay_entries_to_sink_with_decls(&entries, &decl_map, sink.clone());

    let events = sink.0.lock().unwrap();
    assert!(matches!(
        &events[0],
        AgentEvent::Tool(ToolEvent::Started {
            markdown: Some(markdown),
            input,
            ..
        }) if markdown == "README.md" && input == &json!({"path": "README.md"})
    ));
    assert!(matches!(
        &events[2],
        AgentEvent::Tool(ToolEvent::Completed {
            markdown: Some(markdown),
            ..
        }) if markdown == "Result: # Harnx"
    ));
}

#[test]
fn replay_with_kind_propagates_declared_kind() {
    use harnx_core::event::ToolKind;

    // Entry with a tool calls entry containing one call
    let entries = vec![(
        10,
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![ToolCall::new(
                "edit".into(),
                json!({"path": "file.txt"}),
                Some("edit-call".into()),
                None,
            )],
            timestamp: None,
            fence_token: None,
        },
    )];

    // Declaration with Edit kind
    let declaration = ToolDeclaration {
        coalesce: None,
        prompt: None,
        name: "edit".into(),
        description: String::new(),
        parameters: Default::default(),
        mcp_tool_name: None,
        mcp_server_name: None,
        call_template: None,
        result_template: None,
        idempotent_hint: None,
        read_only_hint: None,
        kind: Some(ToolKind::Edit),
    };
    let decl_map = HashMap::from([(declaration.name.clone(), declaration)]);
    let sink = Arc::new(RecordingSink::default());

    replay_entries_to_sink_with_decls(&entries, &decl_map, sink.clone());

    let events = sink.0.lock().unwrap();
    assert_eq!(
        events.len(),
        2,
        "expected Started and LogSeqAssigned events"
    );
    match &events[0] {
        AgentEvent::Tool(ToolEvent::Started { kind, name, .. }) => {
            assert_eq!(name, "edit");
            assert_eq!(
                *kind,
                ToolKind::Edit,
                "replay should propagate declared kind"
            );
        }
        other => panic!("expected Started event, got {other:?}"),
    }
}

#[test]
fn replay_marks_image_attachments_in_user_and_assistant_messages() {
    let image = || MessageContentPart::ImageUrl {
        image_url: ImageUrl {
            url: "cid:abc123".into(),
        },
    };
    let entries = vec![
        (
            10,
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::User,
                content: MessageContent::Array(vec![
                    MessageContentPart::Text {
                        text: "look at this".into(),
                    },
                    image(),
                ]),
                timestamp: None,
                fence_token: None,
            },
        ),
        (
            20,
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::Assistant,
                content: MessageContent::Array(vec![image()]),
                timestamp: None,
                fence_token: None,
            },
        ),
    ];

    assert_replay(
        &entries,
        vec![
            user_event("look at this\n\n[image attachment: cid:abc123]"),
            seq_event(0),
            final_event("[image attachment: cid:abc123]"),
            seq_event(1),
        ],
    );
}

#[test]
fn replay_control_entries_emit_nothing() {
    let entries: Vec<_> = vec![
        SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq: 1,
            fence_token: 7,
            timestamp: None,
            usage: None,
        },
        SessionLogEntry::SubAgentStarted {
            agent: "child-agent".into(),
            session_id: "child-session".into(),
            invocation_id: None,
            tool_call_id: None,
            started_at: None,
        },
        SessionLogEntry::HandoffCommitted {
            target_agent: "next-agent".into(),
            target_session_id: "next-session".into(),
            handoff_tool_call_id: None,
        },
        SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "read-call".into(),
            summary: "approve read".into(),
            fence_token: 7,
        },
        SessionLogEntry::HitlApprovalDecision {
            tool_call_id: "read-call".into(),
            approved: true,
            note: None,
            fence_token: 7,
        },
        SessionLogEntry::DataUrls {
            urls: Default::default(),
        },
        SessionLogEntry::Compress {
            prompt: "summary".into(),
        },
        SessionLogEntry::Clear,
        SessionLogEntry::EditEntries {
            from: 1,
            to: 1,
            replacements: vec![],
        },
        SessionLogEntry::Rewind { after_seq: 1 },
        SessionLogEntry::Unknown,
    ]
    .into_iter()
    .enumerate()
    .map(|(seq, entry)| (seq as u64, entry))
    .collect();

    assert_replay(&entries, vec![]);
}

#[test]
fn replay_empty_entries_emit_nothing() {
    assert_replay(&[], vec![]);
}

#[test]
fn replay_keeps_cancellation_and_error_notices() {
    let entries = vec![
        (
            5,
            SessionLogEntry::Cancel {
                fence_token: 7,
                cancellation_id: None,
                requested_by: None,
                timestamp: None,
            },
        ),
        (
            6,
            SessionLogEntry::Error {
                message: "worker failed".into(),
                fence_token: 7,
                timestamp: None,
            },
        ),
    ];
    assert_replay(
        &entries,
        vec![
            AgentEvent::Notice(NoticeEvent::Warning("Session cancelled".into())),
            AgentEvent::Notice(NoticeEvent::Error("worker failed".into())),
        ],
    );
}

#[test]
fn replay_keeps_precompaction_text_but_numbers_only_active_window() {
    let entries = vec![
        (10, message(MessageRole::User, "old prompt")),
        (20, message(MessageRole::Assistant, "old reply")),
        (
            30,
            SessionLogEntry::Compress {
                prompt: "summary".into(),
            },
        ),
        (40, message(MessageRole::User, "new prompt")),
        (50, message(MessageRole::Assistant, "new reply")),
    ];
    assert_replay(
        &entries,
        vec![
            user_event("old prompt"),
            final_event("old reply"),
            user_event("new prompt"),
            seq_event(0),
            final_event("new reply"),
            seq_event(1),
        ],
    );
}

#[test]
fn replay_effective_entries_keeps_replacement_order_and_shared_physical_sequences() {
    let entries = vec![
        (1, message(MessageRole::User, "original prompt")),
        (2, message(MessageRole::Assistant, "retained reply")),
        (
            8,
            SessionLogEntry::EditEntries {
                from: 1,
                to: 1,
                replacements: vec![
                    serde_yaml::to_string(&message(MessageRole::User, "replacement prompt"))
                        .unwrap(),
                    serde_yaml::to_string(&message(MessageRole::Assistant, "replacement reply"))
                        .unwrap(),
                ],
            },
        ),
    ];
    let effective = apply_log_mutations_nats(&entries).unwrap();
    assert_eq!(
        effective.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        vec![8, 8, 2]
    );
    assert_replay(
        &effective,
        vec![
            user_event("replacement prompt"),
            seq_event(0),
            final_event("replacement reply"),
            seq_event(1),
            final_event("retained reply"),
            seq_event(2),
        ],
    );
}

fn wait_round(text: &str, ids: &[&str]) -> SessionLogEntry {
    SessionLogEntry::ToolCalls {
        text: text.into(),
        thought: None,
        calls: ids
            .iter()
            .map(|id| {
                ToolCall::new(
                    "metis_session_wait".into(),
                    json!({"session_id": "s1", "prompt_id": "p1"}),
                    Some((*id).into()),
                    None,
                )
            })
            .collect(),
        timestamp: None,
        fence_token: None,
    }
}

fn wait_output(id: &str, coalesce_key: Option<&str>) -> ToolOutput {
    ToolOutput {
        user_surfaces: Vec::new(),
        id: Some(id.into()),
        name: "metis_session_wait".into(),
        output: json!({"status": "pending"}),
        markdown: None,
        content: vec![],
        switch_agent: None,
        coalesce_key: coalesce_key.map(str::to_string),
    }
}

fn replayed_started_keys(
    entries: &[(u64, SessionLogEntry)],
    decl_map: &HashMap<String, ToolDeclaration>,
) -> Vec<(String, Option<String>)> {
    let sink = Arc::new(RecordingSink::default());
    replay_entries_to_sink_with_decls(entries, decl_map, sink.clone());
    let events = sink.0.lock().unwrap();
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Tool(ToolEvent::Started {
                id, coalesce_key, ..
            }) => Some((id.clone(), coalesce_key.clone())),
            _ => None,
        })
        .collect()
}

/// Replay reads each call's key from its persisted result. The declaration
/// in force at replay time (here a different rule) never recomputes it, and
/// a legacy result without a key replays unkeyed.
#[test]
fn replay_emits_persisted_keys_and_never_recomputes() {
    let entries = vec![
        (1, wait_round("", &["recorded", "legacy", "no-result"])),
        (
            2,
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![
                    wait_output("recorded", Some("recorded-key")),
                    wait_output("legacy", None),
                ],
                timestamp: None,
            },
        ),
    ];
    let declaration = ToolDeclaration {
        coalesce: Some(harnx_core::tool::CoalesceRule::new(["session_id"])),
        prompt: None,
        name: "metis_session_wait".into(),
        description: String::new(),
        parameters: Default::default(),
        mcp_tool_name: None,
        mcp_server_name: None,
        call_template: None,
        result_template: None,
        idempotent_hint: None,
        read_only_hint: None,
        kind: None,
    };
    let decl_map = HashMap::from([(declaration.name.clone(), declaration)]);

    assert_eq!(
        replayed_started_keys(&entries, &decl_map),
        [
            ("recorded".to_string(), Some("recorded-key".to_string())),
            ("legacy".to_string(), None),
            ("no-result".to_string(), None),
        ]
    );
}

/// Interrupted calls never finished, so their synthetic outputs carry no
/// key even when the call was a keyed polling call.
#[test]
fn interrupted_outputs_are_unkeyed() {
    let calls = vec![ToolCall::new(
        "metis_session_wait".into(),
        json!({"session_id": "s", "prompt_id": "p"}),
        Some("call-1".into()),
        None,
    )];
    let outputs = crate::config::session::interrupted_tool_outputs(&calls, Some("cancel-1"));
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].coalesce_key, None);
    assert!(serde_json::to_value(&outputs[0])
        .unwrap()
        .get("coalesce_key")
        .is_none());
}

/// Providers may reuse a call ID in a later round. Each round's Started reads
/// the key persisted for that round, not one from another round that shares
/// the ID.
#[test]
fn replay_pairs_keys_with_their_own_round_when_call_ids_repeat() {
    let results = |key: Option<&str>| SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: vec![wait_output("reused", key)],
        timestamp: None,
    };
    let entries = vec![
        (1, wait_round("", &["reused"])),
        (2, results(Some("first-key"))),
        (3, wait_round("", &["reused"])),
        (4, results(None)),
        (5, wait_round("", &["reused"])),
        (6, results(Some("third-key"))),
    ];
    assert_eq!(
        replayed_started_keys(&entries, &HashMap::new()),
        [
            ("reused".to_string(), Some("first-key".to_string())),
            ("reused".to_string(), None),
            ("reused".to_string(), Some("third-key".to_string())),
        ]
    );
}
