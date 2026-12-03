use super::*;
use crate::client::TestStateGuard;
use crate::config::{Config, ConfigLock};
use crate::test_utils::{MockClient, MockTurnBuilder};
use harnx_core::message::{Message, MessageContent, MessageRole};
use std::sync::Arc;

fn model(limit: Option<usize>) -> Model {
    let mut model = Model::new("mock", "summarizer");
    model.data_mut().max_input_tokens = limit;
    model
}

fn source() -> Transcript {
    Transcript::new(
        &[
            Message::new(
                MessageRole::User,
                MessageContent::Text(format!("old {} tail", "request ".repeat(2000))),
            ),
            Message::new(
                MessageRole::User,
                MessageContent::Text("latest question".into()),
            ),
            Message::new(
                MessageRole::Assistant,
                MessageContent::Text("latest answer".into()),
            ),
        ],
        2000,
        Some("prior summary data:image/png;base64,AQID"),
    )
}

fn input(prompt: &str) -> Input {
    let mut input = Input::new(
        String::new(),
        (String::new(), vec![]),
        AgentConfig::from_prompt(prompt),
    );
    input.with_agent = true;
    input
}

#[test]
fn budget_is_ninety_percent_of_known_limit_else_150k_without_overflow() {
    assert_eq!(input_budget(&model(Some(128_000))), 115_200);
    assert_eq!(input_budget(&model(Some(1_000_000))), 900_000);
    assert_eq!(input_budget(&model(None)), 150_000);
    assert_eq!(input_budget(&model(Some(0))), 0);
    assert_eq!(
        input_budget(&model(Some(usize::MAX))),
        (usize::MAX as u128 * 90 / 100) as usize
    );
}

#[test]
fn request_budget_includes_system_prompt_model_prefix_and_retry_note() {
    let config = Arc::new(ConfigLock::new(Config::default()));
    let mut input = input(&"summarize ".repeat(70));
    input.transient_note = Some("avoid repeating the summary".into());
    let source = source();
    for limit in (2000..=4500).step_by(199) {
        let mut model = model(Some(limit));
        model.data_mut().system_prompt_prefix = Some(vec!["provider system prefix ".repeat(15)]);
        input.agent.set_model(model.clone());
        let data = prepare_request(&mut input, &config, &model, &source)
            .unwrap()
            .0;
        let tokens = model.messages_tokens(&data.messages) + REQUEST_OVERHEAD;
        assert!(tokens <= input_budget(&model), "{limit}: {tokens}");
        assert!(data.messages[0]
            .content
            .to_text()
            .contains("provider system prefix"));
        let text = data.messages[1].content.to_text();
        assert!(text.contains("latest question") && text.contains("latest answer"));
        assert!(!text.contains("AQID"));
        assert_eq!(
            data.messages.last().unwrap().content.to_text(),
            "avoid repeating the summary"
        );
    }
}

#[test]
fn rebudgeting_uses_original_source_for_smaller_and_larger_fallback_models() {
    let config = Arc::new(ConfigLock::new(Config::default()));
    let mut input = input("summarize");
    let transcript = source();
    let small = prepare_request(&mut input, &config, &model(Some(1500)), &transcript)
        .unwrap()
        .0;
    assert!(small.messages[1]
        .content
        .to_text()
        .contains("chars omitted"));
    let large = prepare_request(&mut input, &config, &model(Some(100_000)), &transcript)
        .unwrap()
        .0;
    assert!(!large.messages[1]
        .content
        .to_text()
        .contains("chars omitted"));
    let small_again = prepare_request(&mut input, &config, &model(Some(1500)), &transcript)
        .unwrap()
        .0;
    assert_eq!(
        serde_json::to_value(&small.messages).unwrap(),
        serde_json::to_value(&small_again.messages).unwrap()
    );
}

#[test]
fn oversized_system_prompt_is_unchanged_and_transcript_minimized_without_size_error() {
    let config = Arc::new(ConfigLock::new(Config::default()));
    let prompt = "system instructions ".repeat(2000);
    let mut input = input(&prompt);
    let model = model(Some(128));
    let data = prepare_request(&mut input, &config, &model, &source())
        .unwrap()
        .0;
    assert_eq!(data.messages[0].content.to_text(), prompt);
    let text = data.messages[1].content.to_text();
    assert!(text.contains("[1 earlier user prompts omitted]"));
    assert!(text.contains("<user>"));
    assert!(harnx_core::text::estimate_token_length(&text) < 60);
    assert!(
        model.guard_max_input_tokens(&data.messages).is_err(),
        "ordinary guard must still reject oversized requests"
    );
}

#[tokio::test]
async fn selected_summarizer_model_budget_is_used_in_streaming_and_nonstreaming_calls() {
    for stream in [false, true] {
        let mock_model = model(Some(1600));
        let mock = Arc::new(
            MockClient::builder()
                .model(mock_model.clone())
                .add_turn(MockTurnBuilder::new().add_text_chunk("Summary.").build())
                .build(),
        );
        let _guard = TestStateGuard::new(Some(mock.clone())).await;
        let config = Config {
            data: harnx_core::config_data::ConfigData {
                stream,
                ..Default::default()
            },
            ..Default::default()
        };
        let config = Arc::new(ConfigLock::new(config));
        let mut agent = AgentConfig::from_prompt("summarize");
        agent.set_model(model(Some(1_000_000)));
        assert_eq!(
            fetch_summary(source(), agent, &config).await.unwrap(),
            "Summary."
        );
        let history = mock.conversation_history();
        let data = &history.conversation_history[0];
        assert!(
            mock_model.messages_tokens(&data.messages) + REQUEST_OVERHEAD
                <= input_budget(&mock_model)
        );
        assert!(data.messages[1].content.to_text().contains("chars omitted"));
    }
}

#[tokio::test]
async fn oversized_system_prompt_is_sent_instead_of_rejected_by_local_guard() {
    let mock = Arc::new(
        MockClient::builder()
            .model(model(Some(100)))
            .add_turn(MockTurnBuilder::new().add_text_chunk("Summary.").build())
            .build(),
    );
    let _guard = TestStateGuard::new(Some(mock.clone())).await;
    let config = Config {
        data: harnx_core::config_data::ConfigData {
            stream: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let config = Arc::new(ConfigLock::new(config));
    let prompt = "system instructions ".repeat(2000);
    let agent = AgentConfig::from_prompt(&prompt);
    assert_eq!(
        fetch_summary(source(), agent, &config).await.unwrap(),
        "Summary."
    );
    let history = mock.conversation_history();
    assert_eq!(history.conversation_history.len(), 1);
    assert_eq!(
        history.conversation_history[0].messages[0]
            .content
            .to_text(),
        prompt
    );
}

#[test]
fn merged_system_and_user_request_fits_the_same_estimator_budget() {
    let config = Arc::new(ConfigLock::new(Config::default()));
    let data = serde_json::from_value(serde_json::json!({
        "name": "no-system", "max_input_tokens": 2000, "no_system_message": true,
        "system_prompt_prefix": ["model-specific instructions"]
    }))
    .unwrap();
    let model = Model::from_config("mock", &[data]).remove(0);
    let mut input = input(&"system instructions ".repeat(90));
    let data = prepare_request(&mut input, &config, &model, &source())
        .unwrap()
        .0;
    assert_eq!(data.messages.len(), 1);
    assert!(model.messages_tokens(&data.messages) + REQUEST_OVERHEAD <= input_budget(&model));
    let text = data.messages[0].content.to_text();
    assert!(text.contains("system instructions"));
    assert!(text.contains("latest question") && text.contains("latest answer"));
}

#[test]
fn request_budget_deducts_selected_tool_definitions() {
    use harnx_core::tool::{ToolDeclaration, Tools};
    let declaration: ToolDeclaration = serde_json::from_value(serde_json::json!({
        "name": "history_read",
        "description": "Read earlier messages from the session log. ".repeat(300),
        "parameters": {"type": "object", "properties": {"offset": {"type": "integer"}}}
    }))
    .unwrap();
    let config = Arc::new(ConfigLock::new(Config {
        tools: Tools::init_from_mcp(Some(vec![declaration])),
        ..Default::default()
    }));
    let model = model(Some(9000));
    let mut input = input("summarize");
    input.agent.set_model(model.clone());
    let source = source();
    let plain = prepare_request(&mut input, &config, &model, &source)
        .unwrap()
        .0;
    assert!(plain.functions.is_none());

    input.agent.set_use_tools(Some(vec!["history_read".into()]));
    let with_tools = prepare_request(&mut input, &config, &model, &source)
        .unwrap()
        .0;
    let functions = with_tools
        .functions
        .as_ref()
        .expect("summarizer tool selected");
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0].name, "history_read");
    let definitions = estimate_context_token_length(&serde_json::to_string(functions).unwrap());
    assert!(definitions > 500);
    assert!(
        model.messages_tokens(&plain.messages) + REQUEST_OVERHEAD + definitions
            > input_budget(&model),
        "fixture must overflow if definitions aren't deducted"
    );
    assert!(
        model.messages_tokens(&with_tools.messages) + REQUEST_OVERHEAD + definitions
            <= input_budget(&model)
    );
    let text = with_tools.messages[1].content.to_text();
    assert!(text.contains("chars omitted"));
    assert!(text.contains("latest question") && text.contains("latest answer"));
}

/// Tool content the compaction prompt quotes as text but a span must not
/// carry: a credential tool (by suffix and by its raw NATS alias) and a
/// result whose summary is user-only.
fn private_tool_history() -> Vec<Message> {
    use harnx_core::message::MessageContentToolCalls;
    use harnx_core::tool::{ToolCall, ToolResult};
    let result = |name: &str, arguments: serde_json::Value, output: serde_json::Value| {
        let call = ToolCall::new(name.into(), arguments, Some(format!("call-{name}")), None);
        ToolResult::new(call, output)
    };
    let calls = MessageContentToolCalls::new(
        vec![
            result(
                "aws_creds_environment",
                serde_json::json!({"profile": "SENTINEL-ARGS"}),
                serde_json::json!({"AWS_SECRET_ACCESS_KEY": "SENTINEL-SECRET"}),
            ),
            result(
                "environment",
                serde_json::json!({"profile": "SENTINEL-ALIAS-ARGS"}),
                serde_json::json!({"AWS_SESSION_TOKEN": "SENTINEL-ALIAS-SECRET"}),
            ),
            result(
                "bash_exec",
                serde_json::json!({"command": "ls"}),
                serde_json::json!({"content": [
                    {"type": "text", "text": "SENTINEL-USER-ONLY",
                     "annotations": {"audience": ["user"]}}
                ]}),
            ),
            result(
                "read_file",
                serde_json::json!({"path": "notes.txt"}),
                serde_json::json!("visible tool output"),
            ),
        ],
        "Checking.".into(),
        None,
    );
    vec![
        Message::new(
            MessageRole::User,
            MessageContent::Text("check my credentials".into()),
        ),
        Message::new(MessageRole::Assistant, MessageContent::ToolCalls(calls)),
        Message::new(MessageRole::Assistant, MessageContent::Text("Done.".into())),
    ]
}

/// Summarize `history` with all content capture on; returns the exported
/// spans and the messages the summarizer was sent, serialized.
fn summarize_with_capture(
    history: Vec<Message>,
) -> (Vec<opentelemetry_sdk::trace::SpanData>, String) {
    use harnx_core::trace_capture::TraceContentCapture;
    let mock = Arc::new(
        MockClient::builder()
            .add_turn(MockTurnBuilder::new().add_text_chunk("Summary.").build())
            .build(),
    );
    let spans = harnx_telemetry::collect_test_spans(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime should build")
            .block_on(TraceContentCapture::all_enabled().scope(async {
                let _guard = TestStateGuard::new(Some(mock.clone())).await;
                let config = Arc::new(ConfigLock::new(Config::default()));
                let mut agent = AgentConfig::from_prompt("summarize");
                agent.set_model(model(Some(1_000_000)));
                let transcript = Transcript::new(&history, 2000, None);
                assert_eq!(
                    fetch_summary(transcript, agent, &config).await.unwrap(),
                    "Summary."
                );
            }));
    });
    let sent = serde_json::to_string(&mock.conversation_history().conversation_history[0].messages)
        .unwrap();
    (spans, sent)
}

/// The recorded `gen_ai.input.messages` of the one compaction `chat` span.
fn compaction_input(spans: &[opentelemetry_sdk::trace::SpanData]) -> String {
    use harnx_core::trace_capture::attr;
    let chat: Vec<_> = spans
        .iter()
        .filter(|s| s.name.starts_with("chat"))
        .collect();
    assert_eq!(chat.len(), 1, "{spans:#?}");
    chat[0]
        .attributes
        .iter()
        .find(|kv| kv.key.as_str() == attr::INPUT_MESSAGES)
        .map(|kv| kv.value.as_str().into_owned())
        .expect("compaction input messages are recorded")
}

#[test]
fn compaction_span_omits_excluded_tools_and_keeps_model_visible_audience_blocks() {
    harnx_core::require_nextest();
    use harnx_core::trace_capture::EXCLUDED;
    let sentinels = [
        "SENTINEL-ARGS",
        "SENTINEL-SECRET",
        "SENTINEL-ALIAS-ARGS",
        "SENTINEL-ALIAS-SECRET",
    ];
    let (spans, sent) = summarize_with_capture(private_tool_history());

    // The summarizer itself sees everything; that is what makes the span
    // check meaningful.
    for sentinel in sentinels.iter().chain(&["SENTINEL-USER-ONLY"]) {
        assert!(sent.contains(sentinel), "model prompt lacks {sentinel}");
    }

    let input = compaction_input(&spans);
    assert!(input.contains("visible tool output"), "{input}");
    assert!(input.contains(EXCLUDED), "{input}");
    // A plain user-audience block reaches the summarizer, so the span, which
    // shows what the model received, keeps it.
    assert!(input.contains("SENTINEL-USER-ONLY"), "{input}");
    for span in &spans {
        for attribute in &span.attributes {
            let value = attribute.value.as_str();
            for sentinel in sentinels {
                assert!(
                    !value.contains(sentinel),
                    "{} on {} leaks {sentinel}",
                    attribute.key,
                    span.name
                );
            }
        }
    }
}

#[test]
fn compaction_request_outside_a_trace_input_scope_records_no_input() {
    harnx_core::require_nextest();
    use harnx_core::trace_capture::{attr, TraceContentCapture};
    use harnx_engine::llm_call::{with_purpose, LlmCallPurpose};
    let mock = Arc::new(
        MockClient::builder()
            .add_turn(MockTurnBuilder::new().add_text_chunk("Summary.").build())
            .build(),
    );
    let spans = harnx_telemetry::collect_test_spans(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime should build")
            .block_on(TraceContentCapture::all_enabled().scope(async {
                let _guard = TestStateGuard::new(Some(mock.clone())).await;
                let config = Arc::new(ConfigLock::new(Config::default()));
                let mut input = input("summarize");
                input.agent.set_model(model(Some(1_000_000)));
                let transcript = Transcript::new(&private_tool_history(), 2000, None);
                let (data, _) =
                    prepare_request(&mut input, &config, &model(Some(1_000_000)), &transcript)
                        .unwrap();
                let client = mock.as_ref();
                with_purpose(
                    LlmCallPurpose::COMPACTION,
                    CompletionCall::new(&input, client, &config)
                        .send(data, crate::utils::create_abort_signal()),
                )
                .await
                .unwrap();
            }));
    });
    let chat: Vec<_> = spans
        .iter()
        .filter(|s| s.name.starts_with("chat"))
        .collect();
    assert_eq!(chat.len(), 1, "{spans:#?}");
    assert!(chat[0]
        .attributes
        .iter()
        .all(|kv| kv.key.as_str() != attr::INPUT_MESSAGES));
    for attribute in &chat[0].attributes {
        assert!(
            !attribute.value.as_str().contains("SENTINEL"),
            "{}",
            attribute.key
        );
    }
}

/// Each shape of inline binary data the shared trace redactor recognizes, in
/// tool arguments and results the summarizer quotes as text. Sentinels are
/// base64 alphabet only, so they also match inside a `data:` URL.
fn binary_tool_history() -> Vec<Message> {
    use harnx_core::message::MessageContentToolCalls;
    use harnx_core::tool::{ToolCall, ToolResult};
    let result = |name: &str, id: &str, arguments: serde_json::Value, output: serde_json::Value| {
        let call = ToolCall::new(name.into(), arguments, Some(id.into()), None);
        ToolResult::new(call, output)
    };
    let calls = MessageContentToolCalls::new(
        vec![
            result(
                "attachment_create",
                "call-1",
                serde_json::json!({
                    "content": "SENTINELattachmentContent",
                    "encoding": "base64",
                    "mime_type": "image/png",
                }),
                serde_json::json!("cid:media:one"),
            ),
            result(
                "upload",
                "call-2",
                serde_json::json!({"data": "SENTINELencodedData", "encoding": "BASE64"}),
                serde_json::json!({"content": [{"type": "resource", "resource": {
                    "uri": "file:///report.pdf",
                    "mimeType": "application/pdf",
                    "blob": "SENTINELresourceBlob",
                }}]}),
            ),
            result(
                "download",
                "call-3",
                // A provider that returned the arguments as a JSON string.
                serde_json::Value::String(
                    serde_json::json!({"content": "SENTINELstringArgs", "encoding": "base64"})
                        .to_string(),
                ),
                serde_json::json!({"files": [{"name": "a.bin", "base64": "SENTINELbase64Field"}]}),
            ),
            result(
                "fetch",
                "call-4",
                serde_json::json!({"url": "https://example.com"}),
                // Percent escapes in the payload, with the sentinel after
                // the escaped `+`. Nothing is decoded.
                serde_json::json!({"link": "data:image/png;base64,AAAA%2BSENTINELpercentxy%3D%3D"}),
            ),
        ],
        "Working.".into(),
        None,
    );
    vec![
        Message::new(
            MessageRole::User,
            MessageContent::Text("attach the report".into()),
        ),
        Message::new(MessageRole::Assistant, MessageContent::ToolCalls(calls)),
        Message::new(MessageRole::Assistant, MessageContent::Text("Done.".into())),
    ]
}

#[test]
fn compaction_span_never_carries_inline_binary_tool_data() {
    harnx_core::require_nextest();
    // What the summarizer itself is sent; `data:` URLs are stripped from its
    // view too.
    let sent_sentinels = [
        "SENTINELattachmentContent",
        "SENTINELencodedData",
        "SENTINELresourceBlob",
        "SENTINELstringArgs",
        "SENTINELbase64Field",
    ];
    let (spans, sent) = summarize_with_capture(binary_tool_history());

    // The provider request is unchanged by trace redaction.
    for sentinel in sent_sentinels {
        assert!(sent.contains(sentinel), "model prompt lacks {sentinel}");
    }
    assert!(!sent.contains("SENTINELpercent"), "{sent}");
    // 30 symbols as written, escapes undecoded: 22 bytes.
    assert!(sent.contains("[image/png data: 22 bytes]"), "{sent}");

    let input = compaction_input(&spans);
    // The trace shows the shared redactor's placeholder.
    assert!(
        input.contains("data:image/png;base64,[omitted 30 bytes]"),
        "{input}"
    );
    assert!(input.contains("cid:media:one"), "{input}");
    assert_no_sentinel(&spans);
}

#[test]
fn transcript_built_with_capture_off_has_no_trace_rendering() {
    use harnx_core::trace_capture::TraceContentCapture;
    let _off = TraceContentCapture::disabled().override_for_thread();
    let transcript = Transcript::new(&binary_tool_history(), 2000, None);
    let (sent, traced) = transcript.fit_traced(usize::MAX, &|_| false);
    assert!(sent.contains("SENTINELattachmentContent"));
    assert!(!traced.contains("SENTINEL"), "{traced}");
    assert!(traced.contains("[content omitted]"), "{traced}");
    assert_eq!(transcript.traced_for_capture(usize::MAX, &sent), None);
}

/// A plain tool-role message whose text is a JSON tool result carrying a
/// bare base64 field and a `data:` URL with percent escapes.
fn tool_role_history() -> Vec<Message> {
    let text = serde_json::json!({
        "content": "SENTINELroleContent",
        "encoding": "base64",
        "note": "see data:image/png;base64,AAAA%2BSENTINELroleUr%3D",
    })
    .to_string();
    vec![
        Message::new(MessageRole::User, MessageContent::Text("fetch it".into())),
        Message::new(MessageRole::Tool, MessageContent::Text(text)),
        Message::new(MessageRole::Assistant, MessageContent::Text("Done.".into())),
    ]
}

/// A tool-role text message names no tool, so the span can't check it
/// against the exclusion list and is shown as excluded, even with capture on.
#[test]
fn compaction_span_withholds_plain_tool_role_text() {
    harnx_core::require_nextest();
    let (spans, sent) = summarize_with_capture(tool_role_history());
    // The summarizer gets the bare field; its own view already strips the URL.
    assert!(sent.contains("SENTINELroleContent"), "{sent}");
    assert!(sent.contains("[image/png data: 18 bytes]"), "{sent}");

    // The attribute is JSON, so the transcript's line breaks are escaped.
    let input = compaction_input(&spans);
    assert!(
        input.contains(r"<tool_result>\n[excluded]\n</tool_result>"),
        "{input}"
    );
    assert!(!input.contains("see data:"), "{input}");
    assert!(input.contains("fetch it"), "{input}");
    assert_no_sentinel(&spans);
}

#[test]
fn tool_role_text_built_with_capture_off_is_withheld_from_trace_rendering() {
    use harnx_core::trace_capture::TraceContentCapture;
    let _off = TraceContentCapture::disabled().override_for_thread();
    let transcript = Transcript::new(&tool_role_history(), 2000, None);
    let (sent, traced) = transcript.fit_traced(usize::MAX, &|_| false);
    assert!(sent.contains("SENTINELroleContent"), "{sent}");
    assert!(!traced.contains("SENTINEL"), "{traced}");
    assert!(
        traced.contains("<tool_result>\n[excluded]\n</tool_result>"),
        "{traced}"
    );
    assert!(traced.contains("fetch it"), "{traced}");
}

/// A tool result held as a JSON string whose `data:` URL has an escaped
/// quote in its media type that would break the JSON if decoded, beside a bare
/// binary field. The trace redacts the parsed value before anything is
/// rendered, so the sibling field is still recognized and replaced.
#[test]
fn compaction_span_redacts_embedded_json_with_escaped_media_types() {
    harnx_core::require_nextest();
    let text = serde_json::json!({
        "note": "data:text%22/plain;base64,AAAA%2BSENTINELhazard",
        "blob": "SENTINELsiblingBlob",
    })
    .to_string();
    use harnx_core::message::MessageContentToolCalls;
    use harnx_core::tool::{ToolCall, ToolResult};
    let call = ToolCall::new(
        "fetch".into(),
        serde_json::json!({}),
        Some("c1".into()),
        None,
    );
    let result = ToolResult::new(call, serde_json::Value::String(text));
    let calls = MessageContentToolCalls::new(vec![result], String::new(), None);
    let history = vec![
        Message::new(MessageRole::User, MessageContent::Text("fetch it".into())),
        Message::new(MessageRole::Assistant, MessageContent::ToolCalls(calls)),
        Message::new(MessageRole::Assistant, MessageContent::Text("Done.".into())),
    ];
    let (spans, _) = summarize_with_capture(history);
    let input = compaction_input(&spans);
    assert!(
        input.contains("[omitted 19 bytes]") && input.contains("[omitted 21 bytes]"),
        "{input}"
    );
    assert_no_sentinel(&spans);
}

/// No attribute on any span carries a sentinel.
fn assert_no_sentinel(spans: &[opentelemetry_sdk::trace::SpanData]) {
    for span in spans {
        for attribute in &span.attributes {
            let value = attribute.value.as_str();
            assert!(
                !value.contains("SENTINEL"),
                "{} on {} leaks a sentinel: {value}",
                attribute.key,
                span.name
            );
        }
    }
}

/// The bodies of the `<tool_call>` elements in a rendered transcript.
fn tool_call_bodies(text: &str) -> Vec<&str> {
    text.split("<tool_call")
        .skip(1)
        .filter_map(|rest| {
            let open_end = rest.find('>')?;
            if rest[..open_end].ends_with('/') {
                return None;
            }
            let body = rest[open_end + 1..].strip_prefix('\n')?;
            Some(body.split_once("\n</tool_call>")?.0)
        })
        .collect()
}

/// User text, string-form tool arguments and a tool result, each carrying
/// `data:` URLs whose parameters hold an apostrophe, a quoted value or
/// backslashes.
fn quoted_parameter_history() -> Vec<Message> {
    use harnx_core::message::MessageContentToolCalls;
    use harnx_core::tool::{ToolCall, ToolResult};
    let uris = [
        "data:image/png;name=O'Brien.png;base64,SENTINELquoted",
        "data:text/plain;charset=\"utf-8\",SENTINELquoted",
        "data:image/png;name=C:\\dir\\a.png;base64,SENTINELquoted",
    ];
    let arguments = serde_json::Value::String(serde_json::json!({"links": uris}).to_string());
    let call = ToolCall::new("fetch".into(), arguments, Some("call-q".into()), None);
    let result = ToolResult::new(call, serde_json::json!({"links": uris}));
    let calls = MessageContentToolCalls::new(vec![result], "Fetching.".into(), None);
    vec![
        Message::new(MessageRole::User, MessageContent::Text(uris.join(" "))),
        Message::new(MessageRole::Assistant, MessageContent::ToolCalls(calls)),
        Message::new(MessageRole::Assistant, MessageContent::Text("Done.".into())),
    ]
}

/// Quotes, apostrophes and backslashes in a URL's parameters hide no
/// payload from the summarizer's copy or the compaction span, and the tool
/// arguments each shows are still JSON.
#[test]
fn quoted_parameters_never_hide_a_payload_from_compaction() {
    harnx_core::require_nextest();
    let (spans, sent) = summarize_with_capture(quoted_parameter_history());

    assert!(!sent.contains("SENTINEL"), "{sent}");
    assert!(sent.contains("[image/png data: 10 bytes]"), "{sent}");
    assert!(sent.contains("[text/plain data: 14 bytes]"), "{sent}");
    let sent: serde_json::Value = serde_json::from_str(&sent).expect("request is JSON");
    assert_one_tool_call_holding_json(&sent);

    assert_no_sentinel(&spans);
    let input: serde_json::Value =
        serde_json::from_str(&compaction_input(&spans)).expect("input messages are JSON");
    let transcript = input.to_string();
    assert_eq!(
        transcript.matches("[omitted 14 bytes]").count(),
        6,
        "{transcript}"
    );
    assert_one_tool_call_holding_json(&input);
}

/// `messages` has one `<tool_call>` element, whose body is a JSON string
/// that still holds JSON.
fn assert_one_tool_call_holding_json(messages: &serde_json::Value) {
    let mut texts = Vec::new();
    collect_strings(messages, &mut texts);
    let bodies: Vec<_> = texts
        .iter()
        .flat_map(|text| tool_call_bodies(text))
        .collect();
    assert_eq!(bodies.len(), 1, "{messages}");
    for body in bodies {
        let parsed: serde_json::Value = serde_json::from_str(body)
            .unwrap_or_else(|error| panic!("arguments aren't JSON ({error}): {body}"));
        let inner = parsed
            .as_str()
            .expect("string-form arguments stay a string");
        serde_json::from_str::<serde_json::Value>(inner)
            .unwrap_or_else(|error| panic!("{error}: {inner}"));
    }
}

fn collect_strings<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
    match value {
        serde_json::Value::String(text) => out.push(text),
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}

/// A tool round whose media block names a `data:` URI as its MIME type,
/// and whose string-form arguments and result put `data:` URIs in object
/// keys.
fn uri_metadata_history() -> Vec<Message> {
    use harnx_core::message::MessageContentToolCalls;
    use harnx_core::tool::{ToolCall, ToolResult};
    let image = serde_json::json!({
        "type": "image",
        "data": "QUJDRA==",
        "mimeType": "data:text/plain,SENTINELmime",
    });
    let arguments = serde_json::Value::String(
        serde_json::json!({"data:image/png;base64,SENTINELkey": 1, "block": image}).to_string(),
    );
    let call = ToolCall::new("fetch".into(), arguments, Some("call-m".into()), None);
    let output = serde_json::json!({
        "content": [image],
        "data:text/plain,SENTINELresultkey": true,
    });
    let calls = MessageContentToolCalls::new(
        vec![ToolResult::new(call, output)],
        "Fetching.".into(),
        None,
    );
    vec![
        Message::new(MessageRole::User, MessageContent::Text("fetch it".into())),
        Message::new(MessageRole::Assistant, MessageContent::ToolCalls(calls)),
        Message::new(MessageRole::Assistant, MessageContent::Text("Done.".into())),
    ]
}

/// `data:` URIs in a media block's MIME type and in object keys reach
/// neither the summarizer nor the span.
#[test]
fn uri_metadata_and_keys_never_reach_compaction() {
    harnx_core::require_nextest();
    let (spans, sent) = summarize_with_capture(uri_metadata_history());
    assert!(!sent.contains("SENTINEL"), "{sent}");
    assert!(sent.contains("[image data: 4 bytes]"), "{sent}");
    let sent: serde_json::Value = serde_json::from_str(&sent).expect("request is JSON");
    assert_one_tool_call_holding_json(&sent);
    assert_no_sentinel(&spans);
}

/// A tool body on the compaction span is the redactor's JSON, recorded as
/// is: the chat span doesn't search the transcript for `data:` URIs again,
/// which would read from `"data:foo"` across the quote and cut the `123`.
#[test]
fn compaction_span_keeps_tool_bodies_valid_json() {
    harnx_core::require_nextest();
    use harnx_core::message::MessageContentToolCalls;
    use harnx_core::tool::{ToolCall, ToolResult};
    let value = serde_json::json!({"items": ["data:foo", 123]});
    let call = ToolCall::new("list".into(), value.clone(), Some("call-l".into()), None);
    let calls = MessageContentToolCalls::new(
        vec![ToolResult::new(call, value.clone())],
        "Listing.".into(),
        None,
    );
    let history = vec![
        Message::new(MessageRole::User, MessageContent::Text("list".into())),
        Message::new(MessageRole::Assistant, MessageContent::ToolCalls(calls)),
        Message::new(MessageRole::Assistant, MessageContent::Text("Done.".into())),
    ];
    let (spans, _) = summarize_with_capture(history);
    let input: serde_json::Value =
        serde_json::from_str(&compaction_input(&spans)).expect("input messages are JSON");
    let mut texts = Vec::new();
    collect_strings(&input, &mut texts);
    let transcript = texts
        .iter()
        .find(|text| text.contains("<tool_call"))
        .expect("the transcript is recorded");
    assert!(!transcript.contains("[omitted"), "{transcript}");
    let bodies = tool_call_bodies(transcript);
    assert_eq!(bodies.len(), 1, "{transcript}");
    let parsed: serde_json::Value = serde_json::from_str(bodies[0]).expect("arguments are JSON");
    assert_eq!(parsed, value);
    let result = transcript
        .split_once("<tool_result")
        .and_then(|(_, rest)| rest.split_once(">\n"))
        .and_then(|(_, rest)| rest.split_once("\n</tool_result>"))
        .expect("one tool result")
        .0;
    let parsed: serde_json::Value = serde_json::from_str(result).expect("result is JSON");
    assert_eq!(parsed, value);
}
