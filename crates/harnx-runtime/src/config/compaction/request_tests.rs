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
/// carry: credential tools by suffix and raw NATS alias. Plain audience
/// summaries remain visible because the model receives them.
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
fn compaction_span_replaces_known_binary_fields_without_changing_live_media_rules() {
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
    // Baseline live compaction replaces only the initial base64 run.
    assert!(sent.contains("SENTINELpercent"), "{sent}");
    assert!(sent.contains("[image/png data: 3 bytes]"), "{sent}");

    let input = compaction_input(&spans);
    // The trace shows the shared redactor's placeholder.
    assert!(input.contains("[omitted 30 bytes]"), "{input}");
    assert!(input.contains("cid:media:one"), "{input}");
    assert_no_sentinel(&spans);
}

#[test]
fn disabled_input_capture_does_not_build_trace_projection() {
    use harnx_core::trace_capture::TraceContentCapture;
    let _off = TraceContentCapture::disabled().override_for_thread();
    let transcript = Transcript::new(&binary_tool_history(), 2000, None);
    let (sent, traced) = transcript.fit_traced(usize::MAX, &|_| false);
    assert!(sent.contains("SENTINELattachmentContent"));
    assert_eq!(traced, sent);
    assert_eq!(transcript.traced_for_capture(usize::MAX, &sent), None);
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

fn collect_strings<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
    match value {
        serde_json::Value::String(text) => out.push(text),
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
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

/// Trace-only placeholders must not alter the summarizer request, even with
/// root string-form arguments and raw base64 that live compaction keeps.
#[test]
fn live_compaction_request_is_independent_of_content_capture() {
    use harnx_core::trace_capture::TraceContentCapture;
    let config = Arc::new(ConfigLock::new(Config::default()));
    let model = model(Some(1_000_000));
    let history = binary_tool_history();
    let prepare = |capture: TraceContentCapture| {
        let _capture = capture.override_for_thread();
        let transcript = Transcript::new(&history, 2000, None);
        let mut input = input("summarize");
        input.agent.set_model(model.clone());
        let (data, _) = prepare_request(&mut input, &config, &model, &transcript).unwrap();
        serde_json::to_value(&data.messages).unwrap()
    };
    let off = prepare(TraceContentCapture::disabled());
    assert_eq!(off, prepare(TraceContentCapture::all_enabled()));
    let sent = off.to_string();
    assert!(sent.contains("SENTINELattachmentContent"), "{sent}");
    assert!(sent.contains("SENTINELstringArgs"), "{sent}");
    assert!(sent.contains("SENTINELpercent"), "{sent}");
}

#[test]
fn experiment_compaction_request_exports_active_session_cohort_not_helper_identity() {
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mock = Arc::new(
                    MockClient::builder()
                        .model(model(Some(1_000_000)))
                        .add_turn(MockTurnBuilder::new().add_text_chunk("Summary.").build())
                        .build(),
                );
                let _guard = TestStateGuard::new(Some(mock)).await;
                let mut config = Config::default();
                let mut session =
                    crate::config::session::new(&config, "compaction-trace", None).unwrap();
                crate::config::session::attach_memory_log(&mut session);
                config.session = Some(session);
                let mut active = AgentConfig::from_markdown("active", "active").unwrap();
                active.set_experiment_telemetry(Some(
                    harnx_core::agent_config::ExperimentTelemetry {
                        label: "trial".into(),
                        arm: harnx_core::agent_config::ExperimentArm::Variant,
                        applied: false,
                    },
                ));
                config.agent = Some(crate::config::Agent::new(active));
                let config = Arc::new(ConfigLock::new(config));
                let mut helper = AgentConfig::from_markdown("compactor", "summarize").unwrap();
                helper.set_model(model(Some(1_000_000)));
                assert_eq!(
                    fetch_summary(source(), helper, &config).await.unwrap(),
                    "Summary."
                );
            });
    });
    crate::test_utils::assert_experiment_helper_request(
        &spans,
        "summarizer",
        "compactor",
        "compaction",
        "variant",
    );
}
