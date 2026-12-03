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
    let (instructions, messages) = project::input(&capture, messages, None);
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

/// A plain tool-role message names no tool, so the exclusion list can't be
/// checked; its text is shown as excluded and still counted in the size.
#[test]
fn plain_tool_role_text_is_shown_as_excluded() {
    let private = "AWS_SECRET_ACCESS_KEY=SENTINELsecret";
    let messages = [Message::new(
        MessageRole::Tool,
        MessageContent::Text(private.into()),
    )];
    let capture = TraceContentCapture::all_enabled();
    let (_, projection) = project::input(&capture, &messages, None);
    assert_eq!(
        projection.value,
        json!([{"role": "tool", "parts": [
            {"type": "text", "content": harnx_core::trace_capture::EXCLUDED}
        ]}])
    );
    let original = json!([{"role": "tool", "parts": [{"type": "text", "content": private}]}]);
    assert_eq!(projection.original_bytes, original.to_string().len());
}

#[test]
fn tool_definitions_redact_data_uri_payloads() {
    let mut tool = declaration("render", "Icon: data:image/png;base64,SECRETICON");
    tool.parameters = JsonSchema::new(json!({
        "type": "object",
        "properties": {
            "blob": {"type": "string", "description": "e.g. data:text/plain,SECRETDOC"},
            "mode": {"enum": ["fast", "slow"]}
        }
    }));
    let projection = project::tool_definitions(std::slice::from_ref(&tool));
    let shown = projection.value.to_string();
    assert!(!shown.contains("SECRET"), "{shown}");
    let definition = &projection.value[0];
    assert_eq!(
        definition["description"],
        "Icon: data:image/png;base64,[omitted 10 bytes]"
    );
    let blob = &definition["parameters"]["properties"]["blob"];
    assert_eq!(blob["type"], "string");
    assert_eq!(
        blob["description"],
        "e.g. data:text/plain,[omitted 9 bytes]"
    );
    assert_eq!(
        definition["parameters"]["properties"]["mode"]["enum"],
        json!(["fast", "slow"])
    );
    // The reported size is the definition as offered.
    let original = json!([{
        "type": "function",
        "name": "render",
        "description": tool.description,
        "parameters": tool.parameters.as_value(),
    }]);
    assert_eq!(projection.original_bytes, original.to_string().len());
}

/// A referenced image's URL can carry a `data:` URI, in a query for
/// example; its payload is replaced like any other, a query value that is a
/// URI is replaced to the end of the value, and an ordinary URL is kept as
/// is.
#[test]
fn image_urls_have_their_data_uri_payloads_replaced() {
    let embedded = "https://example.test/render?image=data:image/png;base64,QUJD";
    let text = "https://example.test/render?image=data:,one(two)three";
    let plain = "https://example.test/chart.png";
    let parts = [embedded, text, plain].map(|url| MessageContentPart::ImageUrl {
        image_url: ImageUrl { url: url.into() },
    });
    let messages = [Message::new(
        MessageRole::User,
        MessageContent::Array(parts.to_vec()),
    )];
    let capture = TraceContentCapture::all_enabled();
    let (_, projection) = project::input(&capture, &messages, None);
    assert_eq!(
        projection.value,
        json!([{"role": "user", "parts": [
            {"type": "uri", "modality": "image",
             "uri": "https://example.test/render?image=data:image/png;base64,[omitted 4 bytes]"},
            {"type": "uri", "modality": "image",
             "uri": "https://example.test/render?image=data:,[omitted 13 bytes]"},
            {"type": "uri", "modality": "image", "uri": plain}
        ]}])
    );
    assert!(super::schema_errors(INPUT_SCHEMA, &projection.value).is_empty());
    let original = json!([{"role": "user", "parts": [
        {"type": "uri", "modality": "image", "uri": embedded},
        {"type": "uri", "modality": "image", "uri": text},
        {"type": "uri", "modality": "image", "uri": plain}
    ]}]);
    assert_eq!(projection.original_bytes, original.to_string().len());
}

/// A payload in a property name or a constraint literal can't be replaced
/// without renaming the property or making literals equal, so the schema is
/// withheld; payloads in prose strings are still replaced in place.
#[test]
fn tool_definitions_withhold_schemas_with_payloads_outside_prose() {
    let schemas = [
        json!({"type": "object", "properties": {"data:,sample": {"type": "string"}}}),
        json!({"type": "object", "properties": {"color": {"enum": ["data:,red", "data:,tan"]}}}),
        json!({"type": "object", "required": ["data:,itemA"]}),
        json!({"type": "object", "dependencies": {"a": ["data:,itemB"]}}),
    ];
    for schema in schemas {
        let mut tool = declaration("render", "Icon: data:,SECRETICON");
        tool.parameters = JsonSchema::new(schema.clone());
        let mut kept = declaration("other", "Plain");
        kept.parameters = JsonSchema::new(json!({
            "type": "object",
            "properties": {"color": {"enum": ["red", "tan"], "description": "see data:,SECRETDOC"}}
        }));
        let projection = project::tool_definitions(&[tool, kept]);
        let shown = projection.value.to_string();
        assert!(!shown.contains("SECRET"), "{shown}");
        let withheld_text = projection.value[0].to_string();
        for payload in ["sample", "red", "tan", "itemA", "itemB"] {
            assert!(!withheld_text.contains(payload), "{schema}: {shown}");
        }
        assert!(super::schema_errors(TOOLS_SCHEMA, &projection.value).is_empty());
        let withheld = &projection.value[0];
        assert_eq!(withheld["name"], "render");
        assert_eq!(withheld["description"], "Icon: data:,[omitted 10 bytes]");
        assert_eq!(withheld.get("parameters"), Some(&Value::Null), "{schema}");
        let other = &projection.value[1]["parameters"]["properties"]["color"];
        assert_eq!(other["enum"], json!(["red", "tan"]));
        assert_eq!(other["description"], "see data:,[omitted 9 bytes]");
    }
}

/// A tool's name is redacted like its description.
#[test]
fn tool_names_have_their_data_uri_payloads_replaced() {
    let tool = declaration("render data:,SECRETNAME", "Plain");
    let projection = project::tool_definitions(&[tool]);
    assert_eq!(
        projection.value[0]["name"],
        "render data:,[omitted 10 bytes]"
    );
    assert!(!projection.value.to_string().contains("SECRET"));
    assert!(super::schema_errors(TOOLS_SCHEMA, &projection.value).is_empty());
}

/// A `data:` URI whose scheme starts inside a query value's payload keeps
/// none of its own payload, and the projection is stable on a second pass.
#[test]
fn image_urls_keep_no_payload_of_a_uri_inside_a_value() {
    let cases = [
        (
            "https://example.test/render#data:,one(data:,salt&pepper)",
            "https://example.test/render#data:,[omitted 21 bytes])",
        ),
        (
            "https://example.test/render#data:,one(data:x&y,secret)",
            "https://example.test/render#data:,[omitted 10 bytes]&y,[omitted 6 bytes])",
        ),
    ];
    let capture = TraceContentCapture::all_enabled();
    for (url, expected) in cases {
        let project_url = |url: &str| {
            let messages = [Message::new(
                MessageRole::User,
                MessageContent::Array(vec![MessageContentPart::ImageUrl {
                    image_url: ImageUrl { url: url.into() },
                }]),
            )];
            let (_, projection) = project::input(&capture, &messages, None);
            projection.value[0]["parts"][0]["uri"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let shown = project_url(url);
        assert_eq!(shown, expected, "{url}");
        for secret in ["pepper", "salt", "secret"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert_eq!(project_url(&shown), shown);
    }
}
