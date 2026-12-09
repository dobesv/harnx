//! D2 replay shapes and part mapping, checked on the projector directly.

use super::super::project;
use super::{call, declaration, result, text_message, INPUT_SCHEMA, SYSTEM_SCHEMA, TOOLS_SCHEMA};
use harnx_core::message::{
    ImageUrl, Message, MessageContent, MessageContentPart, MessageContentToolCalls, MessageRole,
    ToolCallRound,
};
use harnx_core::tool::JsonSchema;
use harnx_core::trace_capture::TraceContentCapture;
use serde_json::{json, Value};

fn input(messages: &[Message]) -> (Option<Value>, Value) {
    let capture = TraceContentCapture::all_enabled();
    let (instructions, messages) = project::input(&capture, messages);
    let messages = messages.value;
    assert!(super::schema_errors(INPUT_SCHEMA, &messages).is_empty());
    let instructions = instructions.map(|projection| projection.value);
    if let Some(instructions) = &instructions {
        assert!(super::schema_errors(SYSTEM_SCHEMA, instructions).is_empty());
    }
    (instructions, messages)
}

fn tool_calls(calls: MessageContentToolCalls) -> Vec<Message> {
    vec![Message::new(
        MessageRole::Assistant,
        MessageContent::ToolCalls(calls),
    )]
}

/// Two calls stored the way an older session saved merged rounds: the
/// `sequence` flag set and no round boundaries.
fn legacy_sequence() -> MessageContentToolCalls {
    let mut calls = MessageContentToolCalls::new(
        vec![
            result("read_file", json!({"path": "a"}), "call-1", json!("A")),
            result("read_file", json!({"path": "b"}), "call-2", json!("B")),
        ],
        "First.\n\nSecond.".into(),
        None,
    );
    calls.sequence = true;
    calls
}

/// The single assistant + tool message pair D2 falls back to.
fn combined(text: &str) -> Value {
    json!([
        {"role": "assistant", "parts": [
            {"type": "text", "content": text},
            {"type": "tool_call", "id": "call-1", "name": "read_file", "arguments": {"path": "a"}},
            {"type": "tool_call", "id": "call-2", "name": "read_file", "arguments": {"path": "b"}}
        ]},
        {"role": "tool", "parts": [
            {"type": "tool_call_response", "id": "call-1", "response": "A"},
            {"type": "tool_call_response", "id": "call-2", "response": "B"}
        ]}
    ])
}

#[test]
fn legacy_sequence_projects_as_one_combined_round() {
    let (_, messages) = input(&tool_calls(legacy_sequence()));
    assert_eq!(messages, combined("First.\n\nSecond."));
}

#[test]
fn inconsistent_rounds_fall_back_to_one_combined_round() {
    let mut calls = legacy_sequence();
    calls.rounds = vec![
        ToolCallRound {
            tool_count: 1,
            text: "First.".into(),
            thought: None,
        },
        ToolCallRound {
            tool_count: 2,
            text: "Second.".into(),
            thought: None,
        },
    ];
    let (_, messages) = input(&tool_calls(calls));
    assert_eq!(messages, combined("First.\n\nSecond."));
}

#[test]
fn missing_ids_are_left_out_and_tool_images_follow_the_responses() {
    let mut no_id = result("screenshot", json!({}), "unused", json!("done"));
    no_id.call.id = None;
    no_id.content = vec![MessageContentPart::ImageUrl {
        image_url: ImageUrl {
            url: "https://example.com/shot.png".into(),
        },
    }];
    let calls = MessageContentToolCalls::new(vec![no_id], String::new(), None);
    let (_, messages) = input(&tool_calls(calls));
    assert_eq!(
        messages,
        json!([
            {"role": "assistant", "parts": [
                {"type": "tool_call", "name": "screenshot", "arguments": {}}
            ]},
            {"role": "tool", "parts": [
                {"type": "tool_call_response", "response": "done"},
                {"type": "uri", "modality": "image", "uri": "https://example.com/shot.png"}
            ]}
        ])
    );
}

#[test]
fn only_leading_system_messages_become_instructions() {
    let messages = vec![
        text_message(MessageRole::System, "Be terse."),
        Message::new(
            MessageRole::System,
            MessageContent::Array(vec![MessageContentPart::Text {
                text: "Use tools.".into(),
            }]),
        ),
        text_message(MessageRole::User, "Hi."),
        text_message(MessageRole::System, "Late note."),
    ];
    let (instructions, messages) = input(&messages);
    assert_eq!(
        instructions,
        Some(json!([
            {"type": "text", "content": "Be terse."},
            {"type": "text", "content": "Use tools."}
        ]))
    );
    assert_eq!(
        messages,
        json!([
            {"role": "user", "parts": [{"type": "text", "content": "Hi."}]},
            {"role": "system", "parts": [{"type": "text", "content": "Late note."}]}
        ])
    );
}

#[test]
fn no_system_message_means_no_instructions() {
    let (instructions, _) = input(&[text_message(MessageRole::User, "Hi.")]);
    assert_eq!(instructions, None);
}

#[test]
fn an_empty_reply_is_one_assistant_message_without_parts() {
    let capture = TraceContentCapture::all_enabled();
    let reply = super::super::Reply {
        text: "",
        thought: Some(""),
        tool_calls: &[call("bash_exec", json!({"command": "ls"}), "call-1")],
    };
    let projection = project::output(&capture, &reply);
    assert_eq!(
        projection.value,
        json!([{"role": "assistant", "parts": [
            {"type": "tool_call", "id": "call-1", "name": "bash_exec", "arguments": {"command": "ls"}}
        ]}])
    );
    assert_eq!(
        projection.original_bytes,
        projection.value.to_string().len()
    );
}

/// Text without structured tool identity stays text; exclusions are name-based.
#[test]
fn plain_tool_role_text_is_preserved() {
    let text = "ordinary data:,sample";
    let (_, messages) = input(&[text_message(MessageRole::Tool, text)]);
    assert_eq!(messages[0]["parts"][0]["content"], text);
}

#[test]
fn definitions_preserve_names_keys_and_schema_literals_under_cap() {
    let mut tool = declaration("data:,name", "Icon: data:image/png;base64,QUJD");
    tool.parameters = JsonSchema::new(json!({"type": "object", "properties": {
        "data:,key": {"type": "string", "description": "data:,description", "default": "data:,default"},
        "mode": {"enum": ["data:,a", "data:,b"], "const": "data:,a"}
    }, "required": ["data:,key"]}));
    let projection = project::tool_definitions(std::slice::from_ref(&tool));
    assert_eq!(
        projection.value,
        json!([{"type": "function", "name": tool.name,
        "description": tool.description, "parameters": tool.parameters.as_value()}])
    );
    assert_eq!(
        projection.original_bytes,
        projection.value.to_string().len()
    );
    assert!(super::schema_errors(TOOLS_SCHEMA, &projection.value).is_empty());
}

#[test]
fn remote_image_urls_are_preserved_with_query_and_fragment_literals() {
    let url = "https://example.com/render?image=data:image/png;base64,QUJD#data:,sample";
    let message = Message::new(
        MessageRole::User,
        MessageContent::Array(vec![MessageContentPart::ImageUrl {
            image_url: ImageUrl { url: url.into() },
        }]),
    );
    let (_, messages) = input(&[message]);
    assert_eq!(messages[0]["parts"][0]["uri"], url);
}

#[test]
fn prose_and_reasoning_are_preserved_without_uri_or_json_scanning() {
    let text = "example data:image/png;base64,QUJD and {\"blob\":\"AAAA\"}";
    let (_, messages) = input(&[text_message(MessageRole::User, text)]);
    assert_eq!(messages[0]["parts"][0]["content"], text);
    let reply = super::super::Reply {
        text,
        thought: Some(text),
        tool_calls: &[],
    };
    let projection = project::output(&TraceContentCapture::all_enabled(), &reply);
    assert_eq!(projection.value[0]["parts"][0]["content"], text);
    assert_eq!(projection.value[0]["parts"][1]["content"], text);
    assert_eq!(
        projection.original_bytes,
        projection.value.to_string().len()
    );
}
