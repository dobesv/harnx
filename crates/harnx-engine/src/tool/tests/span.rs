//! The `tool_call` span `call_tool_with_tracing` exports for a dispatch.
use super::*;
use opentelemetry::{trace::Status, KeyValue, Value as OtelValue};
use opentelemetry_sdk::trace::SpanData;
use tracing::Instrument;

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime should build")
        .block_on(future)
}

fn named<'a>(spans: &'a [SpanData], name: &str) -> &'a SpanData {
    spans
        .iter()
        .find(|span| span.name == name)
        .unwrap_or_else(|| panic!("no {name} span in {spans:#?}"))
}

fn has(span: &SpanData, key: &'static str, value: impl Into<OtelValue>) -> bool {
    span.attributes.contains(&KeyValue::new(key, value))
}

fn attribute<'a>(span: &'a SpanData, key: &str) -> Option<&'a OtelValue> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| &attribute.value)
}

/// Dispatch `call` through the production evaluation path inside a `parent`
/// span and return what was exported.
fn dispatch_spans(provider: MockToolProvider, call: ToolCall) -> Vec<SpanData> {
    harnx_telemetry::collect_test_spans(|| {
        block_on(async {
            let mut ctx = test_context(vec![Arc::new(provider)]);
            ctx.allowed_tool_names.insert(call.name.clone());
            let abort_signal = create_abort_signal();
            let parent = tracing::info_span!("parent");
            let _ = eval_tool_calls(&ctx, vec![call], &abort_signal)
                .instrument(parent)
                .await;
        });
    })
}

#[test]
fn tool_span_exports_the_genai_name_and_identity() {
    harnx_core::require_nextest();
    let call = ToolCall::new(
        "bash_exec".to_string(),
        json!({"command": "ls"}),
        Some("call-7".to_string()),
        None,
    );
    let spans = dispatch_spans(
        MockToolProvider::ok("bash_exec", Duration::ZERO, json!("ok")),
        call,
    );

    let tool = named(&spans, "execute_tool bash_exec");
    let parent = named(&spans, "parent");
    assert_eq!(tool.parent_span_id, parent.span_context.span_id());
    assert_eq!(tool.span_kind, opentelemetry::trace::SpanKind::Client);
    for (key, value) in [
        ("gen_ai.operation.name", "execute_tool"),
        ("gen_ai.tool.name", "bash_exec"),
        ("gen_ai.tool.call.id", "call-7"),
        ("harnx.tool.name", "bash_exec"),
    ] {
        assert!(has(tool, key, value), "expected {key}={value}: {tool:#?}");
    }
    let arguments_bytes = serde_json::to_vec(&json!({"command": "ls"})).unwrap().len();
    assert!(has(
        tool,
        "harnx.tool.arguments_bytes",
        arguments_bytes as i64
    ));
    assert!(!spans.iter().any(|span| span.name == "tool_call"));
}

#[test]
fn failed_tool_span_keeps_its_error_status() {
    harnx_core::require_nextest();
    let spans = dispatch_spans(
        MockToolProvider::err(
            "flaky",
            Duration::ZERO,
            ToolError::Recoverable(anyhow!("retry")),
        ),
        ToolCall::new("flaky".to_string(), json!({}), None, None),
    );

    let tool = named(&spans, "execute_tool flaky");
    assert!(matches!(tool.status, Status::Error { .. }));
    assert!(has(tool, "gen_ai.tool.name", "flaky"));
    // The engine assigns an id before dispatch when the model gave none.
    assert!(attribute(tool, "gen_ai.tool.call.id").is_some());
}

/// Call `call_tool_with_tracing` itself with `tool_call_id` and return the
/// exported `execute_tool echo` span. `eval_tool_calls` always assigns an id,
/// so only a direct call reaches the missing and empty cases.
fn direct_dispatch_span(tool_call_id: Option<&str>) -> SpanData {
    let spans = harnx_telemetry::collect_test_spans(|| {
        block_on(async {
            let provider = MockToolProvider::ok("echo", Duration::ZERO, json!("ok"));
            let abort_signal = create_abort_signal();
            let origin = ToolCallOrigin {
                tool_call_id,
                ..ToolCallOrigin::default()
            };
            let arguments = json!({});
            let leaf = LeafArguments {
                dispatched: arguments.clone(),
                issued: &arguments,
            };
            let result = call_tool_with_tracing(
                &provider,
                "echo",
                leaf,
                origin,
                &abort_signal,
                Arc::new(harnx_core::tool::NoopToolProgress),
            )
            .await;
            assert!(result.output.is_ok(), "mock tool succeeds");
        });
    });
    named(&spans, "execute_tool echo").clone()
}

#[test]
fn tool_span_omits_a_missing_or_empty_call_id() {
    harnx_core::require_nextest();
    for tool_call_id in [None, Some("")] {
        let tool = direct_dispatch_span(tool_call_id);
        assert!(
            attribute(&tool, "gen_ai.tool.call.id").is_none(),
            "{tool_call_id:?} must not export gen_ai.tool.call.id: {tool:#?}"
        );
        assert!(has(&tool, "gen_ai.tool.name", "echo"));
        assert!(has(&tool, "gen_ai.operation.name", "execute_tool"));
    }
    let tool = direct_dispatch_span(Some("call-9"));
    assert!(has(&tool, "gen_ai.tool.call.id", "call-9"));
}
