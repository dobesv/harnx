//! Content capture on the chat span, through the production request paths
//! (`chat_completions_with_data` and `chat_completions_streaming_with_data`).
//! Every content attribute a test sees is validated against the vendored
//! GenAI semconv schemas (`harnx-core/tests/fixtures/semconv-genai/`).

mod projection;

use crate::chat_completions::{chat_completions_streaming_with_data, chat_completions_with_data};
use harnx_client::{
    ChatCompletionsData, ChatCompletionsOutput, ClientCallContext, SseEvent, SseHandler,
};
use harnx_core::abort::create_abort_signal;
use harnx_core::message::{
    ImageUrl, Message, MessageContent, MessageContentPart, MessageContentToolCalls, MessageRole,
};
use harnx_core::tool::{JsonSchema, ToolCall, ToolDeclaration, ToolResult};
use harnx_core::trace_capture::{attr, omitted_placeholder, TraceContentCapture, EXCLUDED};
use harnx_runtime::test_utils::{MockClient, MockTurn, MockTurnBuilder};
use opentelemetry_sdk::trace::SpanData;
use serde_json::{json, Value};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio::sync::Notify;

const FIXTURES: &str = "../../../harnx-core/tests/fixtures/semconv-genai";
const INPUT_SCHEMA: &str =
    include_str!("../../../harnx-core/tests/fixtures/semconv-genai/gen-ai-input-messages.json");
const OUTPUT_SCHEMA: &str =
    include_str!("../../../harnx-core/tests/fixtures/semconv-genai/gen-ai-output-messages.json");
const SYSTEM_SCHEMA: &str = include_str!(
    "../../../harnx-core/tests/fixtures/semconv-genai/gen-ai-system-instructions.json"
);
const TOOLS_SCHEMA: &str =
    include_str!("../../../harnx-core/tests/fixtures/semconv-genai/gen-ai-tool-definitions.json");

/// Each chat content attribute with the schema its value must satisfy.
const CONTENT: [(&str, &str); 4] = [
    (attr::SYSTEM_INSTRUCTIONS, SYSTEM_SCHEMA),
    (attr::INPUT_MESSAGES, INPUT_SCHEMA),
    (attr::TOOL_DEFINITIONS, TOOLS_SCHEMA),
    (attr::OUTPUT_MESSAGES, OUTPUT_SCHEMA),
];

const SENTINEL: &str = "SENTINEL-c0ffee-credential";

const CONTEXT: ClientCallContext<'static> = ClientCallContext {
    user_agent: None,
    dry_run: false,
};

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime should build")
        .block_on(future)
}

fn capture(llm_input: bool, llm_output: bool) -> TraceContentCapture {
    TraceContentCapture {
        llm_input,
        llm_output,
        ..TraceContentCapture::all_enabled()
    }
}

fn capped(max_bytes: usize) -> TraceContentCapture {
    TraceContentCapture {
        max_bytes,
        ..TraceContentCapture::all_enabled()
    }
}

fn text_message(role: MessageRole, text: &str) -> Message {
    Message::new(role, MessageContent::Text(text.to_owned()))
}

fn declaration(name: &str, description: &str) -> ToolDeclaration {
    ToolDeclaration {
        prompt: None,
        name: name.into(),
        description: description.into(),
        parameters: JsonSchema::new(json!({
            "type": "object",
            "properties": {"command": {"type": "string", "description": "What to run"}},
            "required": ["command"]
        })),
        mcp_tool_name: None,
        mcp_server_name: None,
        call_template: None,
        result_template: None,
        idempotent_hint: None,
        read_only_hint: None,
        kind: None,
    }
}

fn call(name: &str, arguments: Value, id: &str) -> ToolCall {
    ToolCall::new(name.into(), arguments, Some(id.into()), None)
}

fn result(name: &str, arguments: Value, id: &str, output: Value) -> ToolResult {
    ToolResult::new(call(name, arguments, id), output)
}

/// A request with a system prompt, a user question and one tool on offer.
fn request(stream: bool, messages: Vec<Message>) -> ChatCompletionsData {
    ChatCompletionsData {
        messages,
        temperature: None,
        top_p: None,
        functions: Some(vec![declaration("bash_exec", "Run a shell command")]),
        stream,
        attachments_dir: None,
    }
}

fn conversation() -> Vec<Message> {
    vec![
        text_message(MessageRole::System, "You are terse."),
        text_message(MessageRole::User, "List the files."),
    ]
}

/// A reply with reasoning, text and a tool call.
fn reply_turn() -> MockTurn {
    MockTurnBuilder::new()
        .add_thought_chunk("Need a listing.")
        .add_text_chunk("Listing now.")
        .add_tool_call_with_id("bash_exec", json!({"command": "ls"}), "call-1")
        .build()
}

/// A handler and the receiver of its display events, which must stay
/// alive: a send to a dropped receiver fails the stream.
fn sse_handler() -> (SseHandler, UnboundedReceiver<SseEvent>) {
    let (tx, rx) = unbounded_channel();
    (SseHandler::new(tx, create_abort_signal()), rx)
}

/// Run one request through the production path that `data.stream` selects,
/// with `config` as the capture configuration, as a turn's model call (the
/// agent loop marks its calls the same way), and return its chat span.
fn chat_span(config: TraceContentCapture, data: ChatCompletionsData, turn: MockTurn) -> SpanData {
    chat_span_as(
        Some(crate::llm_call::LlmCallPurpose::TURN),
        config,
        data,
        turn,
    )
}

/// Like [`chat_span`], under `purpose`, or with no purpose set at all.
fn chat_span_as(
    purpose: Option<crate::llm_call::LlmCallPurpose>,
    config: TraceContentCapture,
    data: ChatCompletionsData,
    turn: MockTurn,
) -> SpanData {
    let spans = harnx_telemetry::collect_test_spans(|| {
        let _capture = config.override_for_thread();
        let send = async {
            let client = MockClient::builder().add_turn(turn).build();
            if data.stream {
                let (mut handler, _events) = sse_handler();
                let _ = chat_completions_streaming_with_data(&client, data, &mut handler, &CONTEXT)
                    .await;
            } else {
                let _ = chat_completions_with_data(&client, data, &CONTEXT).await;
            }
        };
        match purpose {
            Some(purpose) => block_on(crate::llm_call::with_purpose(purpose, send)),
            None => block_on(send),
        }
    });
    only_chat_span(spans)
}

fn only_chat_span(spans: Vec<SpanData>) -> SpanData {
    let mut chats: Vec<_> = spans
        .into_iter()
        .filter(|span| span.name.starts_with("chat"))
        .collect();
    assert_eq!(chats.len(), 1, "expected one chat span");
    chats.remove(0)
}

fn attribute<'a>(span: &'a SpanData, key: &str) -> Option<&'a opentelemetry::Value> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| &attribute.value)
}

fn int(span: &SpanData, key: &str) -> Option<i64> {
    match attribute(span, key)? {
        opentelemetry::Value::I64(value) => Some(*value),
        other => panic!("{key} is not an i64: {other:?}"),
    }
}

fn flag(span: &SpanData, key: &str) -> Option<bool> {
    match attribute(span, key)? {
        opentelemetry::Value::Bool(value) => Some(*value),
        other => panic!("{key} is not a bool: {other:?}"),
    }
}

/// The raw JSON string of a content attribute.
fn raw(span: &SpanData, attr: &str) -> Option<String> {
    attribute(span, attr).map(|value| value.as_str().into_owned())
}

/// A content attribute, parsed.
fn content(span: &SpanData, attr: &str) -> Value {
    let json = raw(span, attr).unwrap_or_else(|| panic!("no {attr} on {:#?}", span.attributes));
    serde_json::from_str(&json).unwrap_or_else(|error| panic!("{attr} is not JSON: {error}"))
}

fn bytes(span: &SpanData, attr: &str) -> i64 {
    int(span, &format!("harnx.{attr}.bytes")).unwrap_or_else(|| panic!("no {attr} size"))
}

fn truncated(span: &SpanData, attr: &str) -> bool {
    flag(span, &format!("harnx.{attr}.truncated")).unwrap_or_else(|| panic!("no {attr} flag"))
}

fn omitted(span: &SpanData, attr: &str) -> Option<i64> {
    int(span, &format!("harnx.{attr}.omitted"))
}

/// Every content attribute or companion present on `span`.
fn content_keys(span: &SpanData) -> Vec<String> {
    span.attributes
        .iter()
        .map(|attribute| attribute.key.as_str().to_owned())
        .filter(|key| {
            CONTENT
                .iter()
                .any(|(attr, _)| key == attr || key.starts_with(&format!("harnx.{attr}.")))
        })
        .collect()
}

fn schema_errors(schema: &str, instance: &Value) -> Vec<String> {
    let schema: Value = serde_json::from_str(schema).expect("schema json");
    let validator = jsonschema::validator_for(&schema).expect("compile schema");
    validator
        .iter_errors(instance)
        .map(|error| error.to_string())
        .collect()
}

/// Validate every content attribute present on `span` against its schema
/// and the byte cap, returning how many there were.
fn assert_valid_content(span: &SpanData, max_bytes: usize) -> usize {
    let mut seen = 0;
    for (attr, schema) in CONTENT {
        let Some(json) = raw(span, attr) else {
            continue;
        };
        seen += 1;
        assert!(
            json.len() <= max_bytes,
            "{attr}: {} > {max_bytes}",
            json.len()
        );
        let value: Value = serde_json::from_str(&json).expect("content attribute is JSON");
        let errors = schema_errors(schema, &value);
        assert!(errors.is_empty(), "{attr} against {FIXTURES}: {errors:?}");
    }
    seen
}

/// No exported attribute value mentions `needle`.
fn assert_absent(span: &SpanData, needle: &str) {
    for attribute in &span.attributes {
        assert!(
            !attribute.value.as_str().contains(needle),
            "{} leaks {needle}",
            attribute.key
        );
    }
}

/// The serialized JSON length of a string value.
fn json_len(value: &str) -> i64 {
    serde_json::to_string(value).expect("string").len() as i64
}

#[test]
fn capture_off_records_no_content_on_either_path() {
    harnx_core::require_nextest();
    for stream in [true, false] {
        let span = chat_span(
            TraceContentCapture::disabled(),
            request(stream, conversation()),
            reply_turn(),
        );
        assert_eq!(content_keys(&span), Vec::<String>::new(), "stream={stream}");
        assert!(attribute(&span, "gen_ai.operation.name").is_some());
    }
}

#[test]
fn input_only_capture_records_instructions_messages_and_tools() {
    harnx_core::require_nextest();
    let span = chat_span(
        capture(true, false),
        request(true, conversation()),
        reply_turn(),
    );

    assert_eq!(assert_valid_content(&span, 65536), 3);
    assert!(raw(&span, attr::OUTPUT_MESSAGES).is_none());
    assert_eq!(
        content(&span, attr::SYSTEM_INSTRUCTIONS),
        json!([{"type": "text", "content": "You are terse."}])
    );
    assert_eq!(
        content(&span, attr::INPUT_MESSAGES),
        json!([{"role": "user", "parts": [{"type": "text", "content": "List the files."}]}])
    );
    let definitions = content(&span, attr::TOOL_DEFINITIONS);
    assert_eq!(definitions[0]["type"], "function");
    assert_eq!(definitions[0]["name"], "bash_exec");
    assert_eq!(definitions[0]["description"], "Run a shell command");
    assert_eq!(definitions[0]["parameters"]["required"], json!(["command"]));
    for (attr, _) in &CONTENT[..3] {
        let json = raw(&span, attr).expect("recorded");
        assert_eq!(bytes(&span, attr), json.len() as i64, "{attr}");
        assert!(!truncated(&span, attr), "{attr}");
        assert_eq!(omitted(&span, attr), None, "{attr}");
    }
}

fn expected_reply() -> Value {
    json!([{
        "role": "assistant",
        "parts": [
            {"type": "reasoning", "content": "Need a listing."},
            {"type": "text", "content": "Listing now."},
            {"type": "tool_call", "id": "call-1", "name": "bash_exec", "arguments": {"command": "ls"}}
        ]
    }])
}

#[test]
fn output_only_capture_records_a_streamed_reply() {
    harnx_core::require_nextest();
    let span = chat_span(
        capture(false, true),
        request(true, conversation()),
        reply_turn(),
    );

    assert_eq!(assert_valid_content(&span, 65536), 1);
    assert_eq!(content(&span, attr::OUTPUT_MESSAGES), expected_reply());
    let json = raw(&span, attr::OUTPUT_MESSAGES).expect("recorded");
    assert_eq!(bytes(&span, attr::OUTPUT_MESSAGES), json.len() as i64);
    assert!(!truncated(&span, attr::OUTPUT_MESSAGES));
}

#[test]
fn output_capture_records_a_non_streamed_reply() {
    harnx_core::require_nextest();
    let output = ChatCompletionsOutput {
        text: "Listing now.".into(),
        thought: Some("Need a listing.".into()),
        tool_calls: vec![call("bash_exec", json!({"command": "ls"}), "call-1")],
        ..Default::default()
    };
    let span = chat_span(
        capture(false, true),
        request(false, conversation()),
        MockTurnBuilder::new().output(output).build(),
    );

    assert_eq!(assert_valid_content(&span, 65536), 1);
    assert_eq!(content(&span, attr::OUTPUT_MESSAGES), expected_reply());
}

#[test]
fn errored_stream_with_buffered_text_records_no_output() {
    harnx_core::require_nextest();
    let turn = MockTurnBuilder::new()
        .add_text_chunk("partial reply")
        .add_error(anyhow::anyhow!("upstream reset"))
        .build();
    let span = chat_span(capture(true, true), request(true, conversation()), turn);

    assert_eq!(
        attribute(&span, "harnx.llm.outcome").map(|v| v.as_str().into_owned()),
        Some("error".into())
    );
    assert!(raw(&span, attr::OUTPUT_MESSAGES).is_none());
    assert_absent(&span, "partial reply");
    // The request itself was sent, so its input is still recorded.
    assert!(raw(&span, attr::INPUT_MESSAGES).is_some());
}

#[test]
fn cancelled_stream_with_buffered_text_records_no_output() {
    harnx_core::require_nextest();
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let turn = MockTurnBuilder::new()
        .add_text_chunk("partial reply")
        .add_gate(reached.clone(), release.clone())
        .add_text_chunk(" never sent")
        .build();
    let spans = harnx_telemetry::collect_test_spans(|| {
        let _capture = capture(true, true).override_for_thread();
        block_on(async {
            let client = MockClient::builder().add_turn(turn).build();
            let (mut handler, _events) = sse_handler();
            let abort = handler.abort();
            let data = request(true, conversation());
            let run = async {
                tokio::join!(
                    chat_completions_streaming_with_data(&client, data, &mut handler, &CONTEXT),
                    async {
                        reached.notified().await;
                        abort.set_ctrlc();
                        release.notify_one();
                    }
                )
            };
            // A stream that fails before the gate never releases it.
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), run)
                .await
                .expect("the stream should reach the gate");
            result.expect("an aborted stream is not an error");
        });
    });
    let span = only_chat_span(spans);

    assert_eq!(
        attribute(&span, "harnx.llm.outcome").map(|v| v.as_str().into_owned()),
        Some("cancelled".into())
    );
    assert!(raw(&span, attr::OUTPUT_MESSAGES).is_none());
    assert_absent(&span, "partial reply");
}

#[test]
fn over_cap_input_is_truncated_and_keeps_its_original_size() {
    harnx_core::require_nextest();
    let long = "é".repeat(4000);
    let messages = vec![text_message(MessageRole::User, &long)];
    let span = chat_span(capped(1024), request(true, messages), reply_turn());

    assert_valid_content(&span, 1024);
    let expected = json!([{"role": "user", "parts": [{"type": "text", "content": long}]}]);
    assert_eq!(
        bytes(&span, attr::INPUT_MESSAGES),
        serde_json::to_string(&expected).expect("json").len() as i64
    );
    assert!(truncated(&span, attr::INPUT_MESSAGES));
    assert_eq!(omitted(&span, attr::INPUT_MESSAGES), None);
    let messages = content(&span, attr::INPUT_MESSAGES);
    let text = messages[0]["parts"][0]["content"].as_str().expect("text");
    assert!(text.contains("…[truncated "), "{text}");
}

#[test]
fn long_history_drops_the_oldest_messages() {
    harnx_core::require_nextest();
    let messages: Vec<_> = (0..40)
        .map(|n| {
            let role = if n % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
            text_message(role, &format!("message {n:02} {}", "x".repeat(80)))
        })
        .collect();
    let span = chat_span(capped(1024), request(true, messages), reply_turn());

    assert_valid_content(&span, 1024);
    let kept = content(&span, attr::INPUT_MESSAGES);
    let kept = kept.as_array().expect("array");
    let dropped = omitted(&span, attr::INPUT_MESSAGES).expect("messages were dropped");
    assert_eq!(kept.len() as i64 + dropped, 40);
    assert!(truncated(&span, attr::INPUT_MESSAGES));
    let last = kept.last().expect("newest kept")["parts"][0]["content"]
        .as_str()
        .expect("text");
    assert!(last.starts_with("message 39 "), "{last}");
    let first = kept[0]["parts"][0]["content"].as_str().expect("text");
    assert!(
        first.starts_with(&format!("message {dropped:02} ")),
        "{first}"
    );
}

/// A user message with an inline base64 image, then an assistant tool
/// round whose call carries a thought signature.
fn binary_history(base64: &str, signature: &str) -> Vec<Message> {
    let image = MessageContentPart::ImageUrl {
        image_url: ImageUrl {
            url: format!("data:image/png;base64,{base64}"),
        },
    };
    let mut signed = call("bash_exec", json!({"command": "ls"}), "call-1");
    signed.thought_signature = Some(signature.into());
    let tool_round = MessageContentToolCalls::new(
        vec![ToolResult::new(signed, json!("a.txt"))],
        String::new(),
        None,
    );
    vec![
        Message::new(
            MessageRole::User,
            MessageContent::Array(vec![
                MessageContentPart::Text {
                    text: "What is this?".into(),
                },
                image,
            ]),
        ),
        Message::new(
            MessageRole::Assistant,
            MessageContent::ToolCalls(tool_round),
        ),
    ]
}

#[test]
fn inline_image_and_thought_signature_become_placeholders() {
    harnx_core::require_nextest();
    let base64 = "iVBORw0KGgo".repeat(200);
    let signature = "EqQBCkYIBxgCKkB".repeat(40);
    let mut signed = call("bash_exec", json!({"command": "pwd"}), "call-2");
    signed.thought_signature = Some(signature.clone());
    let output = ChatCompletionsOutput {
        tool_calls: vec![signed],
        ..Default::default()
    };
    let span = chat_span(
        capture(true, true),
        request(false, binary_history(&base64, &signature)),
        MockTurnBuilder::new().output(output).build(),
    );

    // No system message here, so no system instructions.
    assert_eq!(assert_valid_content(&span, 65536), 3);
    assert_absent(&span, &base64[..40]);
    assert_absent(&span, &signature[..40]);
    let image_placeholder = omitted_placeholder(base64.len());
    let signature_placeholder = omitted_placeholder(signature.len());
    let input = content(&span, attr::INPUT_MESSAGES);
    assert_eq!(
        input[0]["parts"][1],
        json!({"type": "blob", "modality": "image", "mime_type": "image/png", "content": image_placeholder})
    );
    assert_eq!(
        input[1]["parts"][0]["thought_signature"],
        signature_placeholder
    );
    let reply = content(&span, attr::OUTPUT_MESSAGES);
    assert_eq!(
        reply[0]["parts"][0]["thought_signature"],
        signature_placeholder
    );

    // `.bytes` counts the replaced data, not the placeholders.
    let input_json = raw(&span, attr::INPUT_MESSAGES).expect("input");
    assert_eq!(
        bytes(&span, attr::INPUT_MESSAGES),
        input_json.len() as i64 + json_len(&base64) - json_len(&image_placeholder)
            + json_len(&signature)
            - json_len(&signature_placeholder)
    );
    let output_json = raw(&span, attr::OUTPUT_MESSAGES).expect("output");
    assert_eq!(
        bytes(&span, attr::OUTPUT_MESSAGES),
        output_json.len() as i64 + json_len(&signature) - json_len(&signature_placeholder)
    );
    // Placeholders alone don't count as truncation.
    assert!(!truncated(&span, attr::INPUT_MESSAGES));
}

/// Two merged rounds: a credential tool carrying the sentinel, then an
/// ordinary tool.
fn two_round_history() -> Vec<Message> {
    let mut rounds = MessageContentToolCalls::new(
        vec![result(
            "aws_creds_environment",
            json!({"profile": SENTINEL}),
            "call-a",
            json!({"AWS_SECRET_ACCESS_KEY": SENTINEL}),
        )],
        "Fetching credentials.".into(),
        Some("Need creds first.".into()),
    );
    rounds.merge(
        vec![result(
            "bash_exec",
            json!({"command": "aws s3 ls"}),
            "call-b",
            json!("bucket-1"),
        )],
        "Listing buckets.".into(),
        Some("Now list.".into()),
    );
    vec![
        text_message(MessageRole::User, "List my buckets."),
        Message::new(MessageRole::Assistant, MessageContent::ToolCalls(rounds)),
    ]
}

#[test]
fn multi_round_tool_calls_keep_round_order_and_exclude_credentials() {
    harnx_core::require_nextest();
    let span = chat_span(
        capture(true, false),
        request(true, two_round_history()),
        reply_turn(),
    );

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    assert_eq!(
        content(&span, attr::INPUT_MESSAGES),
        json!([
            {"role": "user", "parts": [{"type": "text", "content": "List my buckets."}]},
            {"role": "assistant", "parts": [
                {"type": "reasoning", "content": "Need creds first."},
                {"type": "text", "content": "Fetching credentials."},
                {"type": "tool_call", "id": "call-a", "name": "aws_creds_environment", "arguments": EXCLUDED}
            ]},
            {"role": "tool", "parts": [
                {"type": "tool_call_response", "id": "call-a", "response": EXCLUDED}
            ]},
            {"role": "assistant", "parts": [
                {"type": "reasoning", "content": "Now list."},
                {"type": "text", "content": "Listing buckets."},
                {"type": "tool_call", "id": "call-b", "name": "bash_exec", "arguments": {"command": "aws s3 ls"}}
            ]},
            {"role": "tool", "parts": [
                {"type": "tool_call_response", "id": "call-b", "response": "bucket-1"}
            ]}
        ])
    );
    let arguments = json!({"profile": SENTINEL}).to_string().len() as i64;
    let output = json!({"AWS_SECRET_ACCESS_KEY": SENTINEL}).to_string().len() as i64;
    let json = raw(&span, attr::INPUT_MESSAGES).expect("input");
    assert_eq!(
        bytes(&span, attr::INPUT_MESSAGES),
        json.len() as i64 + arguments + output - 2 * json_len(EXCLUDED)
    );
}

#[test]
fn tool_calls_without_rounds_keep_text_calls_and_responses() {
    harnx_core::require_nextest();
    let calls = MessageContentToolCalls::new(
        vec![
            result("read_file", json!({"path": "a"}), "call-1", json!("A")),
            result(
                "read_file",
                json!({"path": "b"}),
                "call-2",
                json!({"text": "B"}),
            ),
        ],
        "Reading both.".into(),
        Some("Two files.".into()),
    );
    let messages = vec![Message::new(
        MessageRole::Assistant,
        MessageContent::ToolCalls(calls),
    )];
    let span = chat_span(capture(true, false), request(true, messages), reply_turn());

    assert_valid_content(&span, 65536);
    assert_eq!(
        content(&span, attr::INPUT_MESSAGES),
        json!([
            {"role": "assistant", "parts": [
                {"type": "reasoning", "content": "Two files."},
                {"type": "text", "content": "Reading both."},
                {"type": "tool_call", "id": "call-1", "name": "read_file", "arguments": {"path": "a"}},
                {"type": "tool_call", "id": "call-2", "name": "read_file", "arguments": {"path": "b"}}
            ]},
            {"role": "tool", "parts": [
                {"type": "tool_call_response", "id": "call-1", "response": "A"},
                {"type": "tool_call_response", "id": "call-2", "response": {"text": "B"}}
            ]}
        ])
    );
}

#[test]
fn output_only_capture_excludes_a_credential_tool_call() {
    harnx_core::require_nextest();
    let turn = MockTurnBuilder::new()
        .add_text_chunk("Fetching.")
        .add_tool_call_with_id(
            "pkg__aws_creds_environment",
            json!({"profile": SENTINEL}),
            "call-x",
        )
        .build();
    let span = chat_span(capture(false, true), request(true, conversation()), turn);

    assert_eq!(assert_valid_content(&span, 65536), 1);
    assert_absent(&span, SENTINEL);
    let reply = content(&span, attr::OUTPUT_MESSAGES);
    assert_eq!(
        reply[0]["parts"][1],
        json!({"type": "tool_call", "id": "call-x", "name": "pkg__aws_creds_environment", "arguments": EXCLUDED})
    );
    let json = raw(&span, attr::OUTPUT_MESSAGES).expect("output");
    let arguments = json!({"profile": SENTINEL}).to_string().len() as i64;
    assert_eq!(
        bytes(&span, attr::OUTPUT_MESSAGES),
        json.len() as i64 + arguments - json_len(EXCLUDED)
    );
}

/// One tool round carrying `results`, after a user question.
fn tool_round(results: Vec<ToolResult>) -> Vec<Message> {
    vec![
        text_message(MessageRole::User, "Go."),
        Message::new(
            MessageRole::Assistant,
            MessageContent::ToolCalls(MessageContentToolCalls::new(results, String::new(), None)),
        ),
    ]
}

fn image_part(url: String) -> MessageContentPart {
    MessageContentPart::ImageUrl {
        image_url: ImageUrl { url },
    }
}

#[test]
fn excluded_tool_result_images_stay_off_the_chat_span() {
    harnx_core::require_nextest();
    let mut results = Vec::new();
    for (name, id) in [
        ("aws_creds_environment", "call-a"),
        ("environment", "call-b"),
    ] {
        let mut excluded = result(name, json!({}), id, json!({"token": SENTINEL}));
        excluded.content = vec![
            image_part(format!("https://images.example/{SENTINEL}.png")),
            image_part(format!("data:image/png;base64,{SENTINEL}")),
        ];
        results.push(excluded);
    }
    let mut shown = result("plot", json!({}), "call-c", json!("chart"));
    shown.content = vec![image_part("https://images.example/chart.png".into())];
    results.push(shown);
    let span = chat_span(
        capture(true, false),
        request(true, tool_round(results)),
        reply_turn(),
    );

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    let responses = input[2]["parts"].as_array().expect("tool parts");
    // Three responses, then only the non-excluded tool's image.
    assert_eq!(responses.len(), 4, "{input}");
    assert_eq!(
        responses[3],
        json!({"type": "uri", "modality": "image", "uri": "https://images.example/chart.png"})
    );
}

#[test]
fn the_raw_environment_alias_is_excluded_on_the_chat_span() {
    harnx_core::require_nextest();
    let results = vec![result(
        "environment",
        json!({"profile": SENTINEL}),
        "call-e",
        json!({"AWS_SECRET_ACCESS_KEY": SENTINEL}),
    )];
    let turn = MockTurnBuilder::new()
        .add_tool_call_with_id("environment", json!({"profile": SENTINEL}), "call-f")
        .build();
    let span = chat_span(
        capture(true, true),
        request(true, tool_round(results)),
        turn,
    );

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    assert_eq!(input[1]["parts"][0]["arguments"], EXCLUDED);
    assert_eq!(input[2]["parts"][0]["response"], EXCLUDED);
}

/// The provider request serializes a tool's whole output, so a plain
/// user-audience block (a tool's display summary) reaches the model and
/// stays on the chat span. A user-addressed A2UI resource is moved out of
/// the output before the model sees it, so the span leaves it out too.
#[test]
fn the_chat_span_keeps_user_audience_text_the_model_received() {
    harnx_core::require_nextest();
    let summary = json!({"type": "text", "text": "wrote 3 files",
                         "annotations": {"audience": ["user"]}});
    let output = json!({"content": [
        {"type": "text", "text": "visible"},
        summary,
        {"type": "resource", "annotations": {"audience": ["user", "assistant"]},
         "resource": {"uri": "a2ui://surface", "mimeType": "application/a2ui+json",
                      "text": format!("{{\"secret\": \"{SENTINEL}\"}}")}},
    ]});
    let results = vec![result("render", json!({"q": 1}), "call-u", output)];
    let span = chat_span(
        capture(true, false),
        request(true, tool_round(results)),
        reply_turn(),
    );

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    let response = json!({"content": [{"type": "text", "text": "visible"}, summary]});
    assert_eq!(input[2]["parts"][0]["response"], response);
}

#[test]
fn a_request_with_no_purpose_records_no_input() {
    harnx_core::require_nextest();
    let span = chat_span_as(
        None,
        capture(true, true),
        request(false, sentinel_conversation()),
        reply_turn(),
    );
    assert_absent(&span, SENTINEL);
    assert!(raw(&span, attr::INPUT_MESSAGES).is_none());
    assert!(raw(&span, attr::SYSTEM_INSTRUCTIONS).is_none());
    assert!(raw(&span, attr::OUTPUT_MESSAGES).is_some());
}

#[test]
fn attachment_create_base64_arguments_stay_off_the_chat_span() {
    harnx_core::require_nextest();
    let payload = format!("{SENTINEL}QUJDRA");
    let arguments = json!({"content": payload, "encoding": "base64", "mime_type": "image/png"});
    let results = vec![result(
        "attachment_create",
        arguments.clone(),
        "call-1",
        json!("cid:media:x"),
    )];
    let turn = MockTurnBuilder::new()
        .add_tool_call_with_id("attachment_create", arguments, "call-2")
        .build();
    let span = chat_span(
        capture(true, true),
        request(true, tool_round(results)),
        turn,
    );

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    let placeholder = omitted_placeholder(payload.len());
    let input = content(&span, attr::INPUT_MESSAGES);
    assert_eq!(input[1]["parts"][0]["arguments"]["content"], placeholder);
    let reply = content(&span, attr::OUTPUT_MESSAGES);
    assert_eq!(reply[0]["parts"][0]["arguments"]["content"], placeholder);
}

#[test]
fn uppercase_data_uris_become_placeholders_on_the_chat_span() {
    harnx_core::require_nextest();
    let messages = vec![
        Message::new(
            MessageRole::User,
            MessageContent::Array(vec![
                MessageContentPart::Text {
                    text: format!("inline DATA:image/png;BASE64,{SENTINEL} here"),
                },
                image_part(format!("DATA:image/png;base64,{SENTINEL}")),
            ]),
        ),
        Message::new(
            MessageRole::Assistant,
            MessageContent::ToolCalls(MessageContentToolCalls::new(
                vec![result(
                    "fetch",
                    json!({"url": format!("Data:text/plain;base64,{SENTINEL}")}),
                    "call-d",
                    json!(format!(
                        "got DATA:application/octet-stream;base64,{SENTINEL}"
                    )),
                )],
                String::new(),
                None,
            )),
        ),
    ];
    let turn = MockTurnBuilder::new()
        .add_text_chunk(format!("DATA:image/gif;base64,{SENTINEL}"))
        .build();
    let span = chat_span(capture(true, true), request(true, messages), turn);

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    assert_eq!(input[0]["parts"][1]["type"], "blob");
    assert_eq!(input[0]["parts"][1]["mime_type"], "image/png");
}

/// Like [`chat_span`], with the request sent under `purpose` and, if given,
/// an explicit trace input scope.
fn scoped_chat_span(
    purpose: crate::llm_call::LlmCallPurpose,
    trace_input: Option<super::TraceInput>,
    data: ChatCompletionsData,
) -> SpanData {
    let spans = harnx_telemetry::collect_test_spans(|| {
        let _capture = capture(true, true).override_for_thread();
        block_on(crate::llm_call::with_purpose(purpose, async {
            let client = MockClient::builder().add_turn(reply_turn()).build();
            let send = chat_completions_with_data(&client, data, &CONTEXT);
            let _ = match trace_input {
                Some(input) => super::with_trace_input(input, send).await,
                None => send.await,
            };
        }));
    });
    only_chat_span(spans)
}

fn sentinel_conversation() -> Vec<Message> {
    vec![
        text_message(MessageRole::System, &format!("system {SENTINEL}")),
        text_message(MessageRole::User, &format!("user {SENTINEL}")),
    ]
}

#[test]
fn withheld_trace_input_records_no_instructions_or_messages() {
    harnx_core::require_nextest();
    let span = scoped_chat_span(
        crate::llm_call::LlmCallPurpose::TURN,
        Some(super::TraceInput::Withheld),
        request(false, sentinel_conversation()),
    );
    assert_absent(&span, SENTINEL);
    assert!(raw(&span, attr::INPUT_MESSAGES).is_none());
    assert!(raw(&span, attr::SYSTEM_INSTRUCTIONS).is_none());
    assert!(raw(&span, attr::OUTPUT_MESSAGES).is_some());
}

#[test]
fn non_turn_requests_without_a_trace_input_record_no_input() {
    harnx_core::require_nextest();
    use crate::llm_call::LlmCallPurpose;
    // Title, compaction and any purpose added later fail closed.
    for purpose in [
        LlmCallPurpose::TITLE,
        LlmCallPurpose::COMPACTION,
        LlmCallPurpose("some-future-purpose"),
    ] {
        let span = scoped_chat_span(purpose, None, request(false, sentinel_conversation()));
        assert_absent(&span, SENTINEL);
        assert!(raw(&span, attr::INPUT_MESSAGES).is_none(), "{purpose:?}");
        assert!(
            raw(&span, attr::SYSTEM_INSTRUCTIONS).is_none(),
            "{purpose:?}"
        );
        assert!(raw(&span, attr::OUTPUT_MESSAGES).is_some(), "{purpose:?}");
    }
}

#[test]
fn non_turn_requests_with_a_trace_input_record_it() {
    harnx_core::require_nextest();
    let recorded = vec![text_message(MessageRole::User, "redacted copy")];
    let span = scoped_chat_span(
        crate::llm_call::LlmCallPurpose::TITLE,
        Some(super::TraceInput::Messages(recorded)),
        request(false, sentinel_conversation()),
    );
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    assert_eq!(input[0]["parts"][0]["content"], "redacted copy");
}

/// A caller's already-redacted block is recorded as is, so JSON inside it
/// stays valid; the text around it, and every other part, is still
/// searched for `data:` URIs.
#[test]
fn an_already_redacted_block_is_not_searched_again() {
    harnx_core::require_nextest();
    let block = "<tool_result name=\"list\">\n[\"data:foo\",123]\n</tool_result>";
    let user = format!("data:a;base64,{SENTINEL} before\n{block}\nafter data:b,{SENTINEL}");
    let system = format!("system data:c;base64,{SENTINEL}");
    let omitted = format!("[omitted {} bytes]", SENTINEL.len());
    let messages = vec![
        text_message(MessageRole::System, &system),
        text_message(MessageRole::User, &user),
    ];
    let span = scoped_chat_span(
        crate::llm_call::LlmCallPurpose::COMPACTION,
        Some(super::TraceInput::Redacted {
            messages: messages.clone(),
            redacted: block.to_owned(),
        }),
        request(false, sentinel_conversation()),
    );
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    let text = input[0]["parts"][0]["content"].as_str().expect("text part");
    assert!(text.contains(block), "{text}");
    assert!(
        text.starts_with(&format!("data:a;base64,{omitted} before")),
        "{text}"
    );
    assert!(text.ends_with(&format!("after data:b,{omitted}")), "{text}");
    let instructions = content(&span, attr::SYSTEM_INSTRUCTIONS);
    assert_eq!(
        instructions[0]["content"],
        format!("system data:c;base64,{omitted}")
    );

    // The same messages without the marker: a second search cuts the JSON.
    let span = scoped_chat_span(
        crate::llm_call::LlmCallPurpose::COMPACTION,
        Some(super::TraceInput::Messages(messages)),
        request(false, sentinel_conversation()),
    );
    let input = content(&span, attr::INPUT_MESSAGES);
    let text = input[0]["parts"][0]["content"].as_str().expect("text part");
    assert!(text.contains("[\"data:foo\",[omitted 3 bytes]]"), "{text}");
}

/// Every image in a result's content goes to the model whatever its
/// block's audience, so the chat span shows them all; inline payloads are
/// still placeholders.
#[test]
fn images_of_a_result_with_user_audience_blocks_stay_on_the_chat_span() {
    harnx_core::require_nextest();
    let output = json!({"content": [
        {"type": "text", "text": "visible"},
        {"type": "image", "data": SENTINEL, "mimeType": "image/png",
         "annotations": {"audience": ["user"]}},
    ]});
    let mut tagged = result("render", json!({}), "call-p", output);
    tagged.content = vec![image_part(format!("data:image/png;base64,{SENTINEL}"))];
    let mut shown = result("plot", json!({}), "call-q", json!("chart"));
    shown.content = vec![image_part("https://images.example/chart.png".into())];
    let span = chat_span(
        capture(true, false),
        request(true, tool_round(vec![tagged, shown])),
        reply_turn(),
    );

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    let responses = input[2]["parts"].as_array().expect("tool parts");
    // Two responses, then each result's image.
    assert_eq!(responses.len(), 4, "{input}");
    assert_eq!(responses[2]["type"], "blob", "{input}");
    assert_eq!(
        responses[3],
        json!({"type": "uri", "modality": "image", "uri": "https://images.example/chart.png"})
    );
}

/// A user message, string-form tool arguments and a tool result, each
/// carrying `data:` URIs whose parameters hold an apostrophe, a quoted
/// value or backslashes.
#[test]
fn payloads_of_uris_with_quoted_parameters_stay_off_the_chat_span() {
    harnx_core::require_nextest();
    let uris = [
        format!("data:image/png;name=O'Brien.png;base64,{SENTINEL}"),
        format!("data:text/plain;charset=\"utf-8\",{SENTINEL}"),
        format!("data:image/png;name=C:\\dir\\a.png;base64,{SENTINEL}"),
    ];
    let arguments = Value::String(json!({"links": uris}).to_string());
    let results = vec![result("fetch", arguments, "call-q", json!({"links": uris}))];
    let mut messages = tool_round(results);
    messages.insert(0, text_message(MessageRole::User, &uris.join(" ")));
    let span = chat_span(capture(true, false), request(true, messages), reply_turn());

    assert_valid_content(&span, 65536);
    assert_absent(&span, SENTINEL);
    let input = content(&span, attr::INPUT_MESSAGES);
    let placeholder = format!("[omitted {} bytes]", SENTINEL.len());
    // Three in the text, three in the arguments, three in the result.
    assert_eq!(
        input.to_string().matches(&placeholder).count(),
        9,
        "{input}"
    );
    let call = input
        .as_array()
        .expect("messages")
        .iter()
        .flat_map(|message| message["parts"].as_array().expect("parts"))
        .find(|part| part["type"] == "tool_call")
        .expect("a tool call");
    let arguments = call["arguments"].as_str().expect("string-form arguments");
    let parsed: Value = serde_json::from_str(arguments)
        .unwrap_or_else(|error| panic!("arguments no longer hold JSON ({error}): {arguments}"));
    assert_eq!(parsed["links"].as_array().map(Vec::len), Some(3));
}
