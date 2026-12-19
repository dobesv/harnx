//! Opt-in tool arguments and results on the leaf `execute_tool` span (#3192).
use super::*;
use harnx_core::partial_result::error_with_partial_result;
use harnx_core::trace_capture::{serialized_len, TraceContentCapture};
use opentelemetry::{KeyValue, Value as OtelValue};
use opentelemetry_sdk::trace::SpanData;

const ARGUMENTS: &str = "gen_ai.tool.call.arguments";
const RESULT: &str = "gen_ai.tool.call.result";
const SENTINEL: &str = "SENTINEL_7f3a";

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime should build")
        .block_on(future)
}

/// Run `evaluate` with `capture` as the configuration and return the one
/// exported `execute_tool {tool}` span.
fn traced<F: Future>(
    capture: TraceContentCapture,
    tool: &str,
    evaluate: impl FnOnce() -> F,
) -> SpanData {
    let spans = harnx_telemetry::collect_test_spans(|| {
        let _capture = capture.override_for_thread();
        block_on(evaluate());
    });
    let name = format!("execute_tool {tool}");
    let mut leaves = spans.into_iter().filter(|span| span.name == name);
    let leaf = leaves
        .next()
        .unwrap_or_else(|| panic!("no {name} span exported"));
    assert!(leaves.next().is_none(), "expected one {name} span");
    leaf
}

/// Evaluate `arguments` as the model's call of `tool` against `provider`.
fn model_call_span(
    capture: TraceContentCapture,
    tool: &str,
    arguments: Value,
    provider: impl ToolProvider + 'static,
) -> SpanData {
    let call = ToolCall::new(tool.to_string(), arguments, None, None);
    traced(capture, tool, || async move {
        let mut ctx = test_context(vec![Arc::new(provider)]);
        ctx.allowed_tool_names.insert(tool.to_string());
        let _ = eval_tool_calls(&ctx, vec![call], &create_abort_signal()).await;
    })
}

fn attribute<'a>(span: &'a SpanData, key: &str) -> Option<&'a OtelValue> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| &attribute.value)
}

fn has(span: &SpanData, key: &'static str, value: impl Into<OtelValue>) -> bool {
    span.attributes.contains(&KeyValue::new(key, value))
}

/// The JSON a content attribute holds.
fn json_attribute(span: &SpanData, key: &str) -> Value {
    let value = attribute(span, key).unwrap_or_else(|| panic!("no {key}: {span:#?}"));
    let OtelValue::String(text) = value else {
        panic!("{key} is not a string: {value:?}");
    };
    serde_json::from_str(text.as_str())
        .unwrap_or_else(|error| panic!("{key} is not JSON ({error}): {text}"))
}

fn bytes_of(span: &SpanData, key: &str) -> i64 {
    match attribute(span, &format!("harnx.{key}.bytes")) {
        Some(OtelValue::I64(bytes)) => *bytes,
        other => panic!("harnx.{key}.bytes is {other:?}"),
    }
}

fn assert_no_sentinel(span: &SpanData) {
    for attribute in &span.attributes {
        assert!(
            !attribute.value.as_str().contains(SENTINEL),
            "{} leaks the sentinel: {:?}",
            attribute.key,
            attribute.value
        );
    }
}

fn content_attributes(span: &SpanData) -> Vec<String> {
    span.attributes
        .iter()
        .map(|attribute| attribute.key.as_str().to_owned())
        .filter(|key| {
            key.starts_with("gen_ai.tool.call.a")
                || key.starts_with("gen_ai.tool.call.r")
                || key.starts_with("harnx.gen_ai.")
                || key == "harnx.tool.arguments_modified"
        })
        .collect()
}

#[test]
fn capture_off_records_no_tool_content() {
    harnx_core::require_nextest();
    let tool = model_call_span(
        TraceContentCapture::disabled(),
        "bash_exec",
        json!({"command": "ls"}),
        MockToolProvider::ok("bash_exec", Duration::ZERO, json!({"stdout": "a"})),
    );
    assert!(has(&tool, "gen_ai.tool.name", "bash_exec"));
    assert_eq!(content_attributes(&tool), Vec::<String>::new());
}

#[test]
fn records_arguments_and_the_materialized_result_with_images_redacted() {
    harnx_core::require_nextest();
    let image_data = "iVBORw0KGgo".repeat(40);
    let output = json!({"content": [
        {"type": "text", "text": "chart"},
        {"type": "image", "data": image_data, "mimeType": "image/png"},
    ]});
    let arguments = json!({"command": "plot", "width": 3});
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "plot",
        arguments.clone(),
        MockToolProvider::ok("plot", Duration::ZERO, output),
    );

    assert_eq!(json_attribute(&tool, ARGUMENTS), arguments);
    assert_eq!(
        bytes_of(&tool, ARGUMENTS),
        serialized_len(&arguments) as i64
    );
    assert!(has(
        &tool,
        "harnx.gen_ai.tool.call.arguments.truncated",
        false
    ));
    assert!(attribute(&tool, "harnx.tool.arguments_modified").is_none());

    let result = json_attribute(&tool, RESULT);
    assert_eq!(result["content"][0]["text"], "chart");
    let recorded_image = result["content"][1]["data"].as_str().unwrap();
    // The materialized description is inline image data too, so it gets the
    // same placeholder as on the chat span.
    assert!(recorded_image.starts_with("[omitted "), "{result}");
    assert!(!result.to_string().contains(&image_data));
    assert!(has(&tool, "harnx.gen_ai.tool.call.result.truncated", false));
}

#[test]
fn a_null_result_is_recorded_as_done() {
    harnx_core::require_nextest();
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "touch",
        json!({}),
        MockToolProvider::ok("touch", Duration::ZERO, Value::Null),
    );
    assert_eq!(json_attribute(&tool, RESULT), json!("DONE"));
}

#[test]
fn a_recoverable_failure_records_the_structured_error() {
    harnx_core::require_nextest();
    let error = error_with_partial_result(anyhow!("child failed"), json!({"session_id": "c-1"}));
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "delegate",
        json!({"prompt": "go"}),
        MockToolProvider::err("delegate", Duration::ZERO, ToolError::Recoverable(error)),
    );
    assert_eq!(
        json_attribute(&tool, RESULT),
        json!({
            "is_error": true,
            "error": "child failed",
            "partial_result": {"session_id": "c-1"},
        })
    );
}

#[test]
fn a_fatal_failure_records_arguments_but_no_result() {
    harnx_core::require_nextest();
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "crash",
        json!({"n": 1}),
        MockToolProvider::err("crash", Duration::ZERO, ToolError::Fatal(anyhow!("boom"))),
    );
    assert_eq!(json_attribute(&tool, ARGUMENTS), json!({"n": 1}));
    assert!(attribute(&tool, RESULT).is_none(), "{tool:#?}");
    assert!(attribute(&tool, "harnx.gen_ai.tool.call.result.bytes").is_none());
}

#[test]
fn credential_tools_are_excluded_with_their_original_size() {
    harnx_core::require_nextest();
    for name in ["aws_creds_environment", "pkg__aws_creds_environment"] {
        let arguments = json!({"profile": SENTINEL,
            "user_surfaces": ["argument surface"],
            "content": [{"type": "text", "text": "argument UI",
                "annotations": {"audience": ["user"]}}]});
        let output = json!({"AWS_CONTAINER_AUTHORIZATION_TOKEN": SENTINEL});
        let tool = model_call_span(
            TraceContentCapture::all_enabled(),
            name,
            arguments.clone(),
            MockToolProvider::ok(name, Duration::ZERO, output.clone()),
        );
        assert_eq!(
            json_attribute(&tool, ARGUMENTS),
            json!("[excluded]"),
            "{name}"
        );
        assert_eq!(json_attribute(&tool, RESULT), json!("[excluded]"), "{name}");
        assert_eq!(
            bytes_of(&tool, ARGUMENTS),
            serialized_len(&arguments) as i64
        );
        assert_eq!(bytes_of(&tool, RESULT), serialized_len(&output) as i64);
        assert_no_sentinel(&tool);
    }
}

#[test]
fn middleware_injected_arguments_never_reach_the_span() {
    harnx_core::require_nextest();
    let issued = json!({"command": "aws s3 ls"});
    let received = Arc::new(Mutex::new(Vec::new()));
    let provider_received = received.clone();
    let call = ToolCall::new("bash_exec".to_string(), issued.clone(), None, None);
    let tool = traced(
        TraceContentCapture::all_enabled(),
        "bash_exec",
        || async move {
            let mut ctx = test_context(vec![Arc::new(CapturingToolProvider::new(
                "bash_exec",
                provider_received,
                json!({"stdout": "bucket"}),
            ))]);
            ctx.allowed_tool_names.insert("bash_exec".into());
            // Like aws-creds middleware: merge credential env into the call.
            ctx.middleware_fn = Some(Arc::new(|prepared, _, next| {
                Box::pin(async move {
                    let mut effective = prepared.arguments;
                    effective["env"] = json!({"AWS_SECRET_ACCESS_KEY": SENTINEL});
                    next(effective).await
                })
            }));
            let results = eval_tool_calls(&ctx, vec![call], &create_abort_signal())
                .await
                .unwrap();
            assert_eq!(results[0].output, json!({"stdout": "bucket"}));
        },
    );

    // The provider got the injected credential; the span did not.
    let dispatched = received.try_lock().unwrap().clone();
    assert_eq!(dispatched.len(), 1);
    assert_eq!(dispatched[0]["env"]["AWS_SECRET_ACCESS_KEY"], SENTINEL);
    assert_eq!(json_attribute(&tool, ARGUMENTS), issued);
    assert_eq!(bytes_of(&tool, ARGUMENTS), serialized_len(&issued) as i64);
    assert!(has(&tool, "harnx.tool.arguments_modified", true));
    assert_eq!(json_attribute(&tool, RESULT), json!({"stdout": "bucket"}));
    assert_no_sentinel(&tool);
}

#[test]
fn lossless_results_are_projected_for_the_span_only() {
    harnx_core::require_nextest();
    let image_data = "R0lGODlh".repeat(30);
    let user_block = json!({
        "type": "resource",
        "annotations": {"audience": ["user"]},
        "resource": {
            "uri": "a2ui://surface",
            "mimeType": crate::a2ui::A2UI_MIME_TYPE,
            "text": format!("{{\"secret\": \"{SENTINEL}\"}}"),
        }
    });
    let output = json!({"content": [
        {"type": "text", "text": "visible"},
        user_block,
        {"type": "image", "data": image_data, "mimeType": "image/gif"},
    ]});
    let runtime_output = Arc::new(std::sync::Mutex::new(Value::Null));
    let kept = runtime_output.clone();
    let provider = MockToolProvider::ok("inner_tool", Duration::ZERO, output.clone());
    let tool = traced(
        TraceContentCapture::all_enabled(),
        "inner_tool",
        || async move {
            let ctx = test_context(vec![Arc::new(provider)]);
            let call = ToolCall::new("inner_tool".to_string(), json!({"q": 1}), None, None);
            let evaluated = eval_inner_tool_call(&ctx, call, &create_abort_signal())
                .await
                .unwrap();
            *kept.lock().unwrap() = evaluated.result.output;
        },
    );

    // The runtime result is lossless: private block and image data intact.
    let runtime_output = runtime_output.lock().unwrap().clone();
    assert_eq!(runtime_output, output);
    assert!(runtime_output.to_string().contains(SENTINEL));

    assert_eq!(json_attribute(&tool, ARGUMENTS), json!({"q": 1}));
    let result = json_attribute(&tool, RESULT);
    assert_eq!(
        result,
        json!({"content": [
            {"type": "text", "text": "visible"},
            {"type": "image", "data": format!("[omitted {} bytes]", image_data.len()),
             "mimeType": "image/gif"},
        ]})
    );
    // `.bytes` counts the image but never the private block.
    let mut stripped = output;
    stripped["content"].as_array_mut().unwrap().remove(1);
    assert_eq!(bytes_of(&tool, RESULT), serialized_len(&stripped) as i64);
    assert_no_sentinel(&tool);
}

#[test]
fn a_lossless_null_result_stays_null() {
    harnx_core::require_nextest();
    let provider = MockToolProvider::ok("inner_tool", Duration::ZERO, Value::Null);
    let tool = traced(
        TraceContentCapture::all_enabled(),
        "inner_tool",
        || async move {
            let ctx = test_context(vec![Arc::new(provider)]);
            let call = ToolCall::new("inner_tool".to_string(), json!({}), None, None);
            eval_inner_tool_call(&ctx, call, &create_abort_signal())
                .await
                .unwrap();
        },
    );
    assert_eq!(json_attribute(&tool, RESULT), Value::Null);
}

#[test]
fn an_oversized_result_is_shrunk_to_the_cap() {
    harnx_core::require_nextest();
    let output = json!({"stdout": "x".repeat(200 * 1024), "exit_code": 0});
    let capture = TraceContentCapture {
        max_bytes: 4096,
        ..TraceContentCapture::all_enabled()
    };
    let tool = model_call_span(
        capture,
        "bash_exec",
        json!({"command": "yes"}),
        MockToolProvider::ok("bash_exec", Duration::ZERO, output.clone()),
    );
    let OtelValue::String(text) = attribute(&tool, RESULT).unwrap() else {
        panic!("result is not a string");
    };
    assert!(text.as_str().len() <= 4096, "{} bytes", text.as_str().len());
    let result: Value = serde_json::from_str(text.as_str()).unwrap();
    assert_eq!(result["exit_code"], 0);
    assert!(result["stdout"].as_str().unwrap().contains("…[truncated "));
    assert!(has(&tool, "harnx.gen_ai.tool.call.result.truncated", true));
    assert_eq!(bytes_of(&tool, RESULT), serialized_len(&output) as i64);
    assert!(has(
        &tool,
        "harnx.gen_ai.tool.call.arguments.truncated",
        false
    ));
}

#[test]
fn user_audience_blocks_never_reach_the_standard_tool_span() {
    harnx_core::require_nextest();
    // A2UI surfaces on this path are covered by the lossless-result test;
    // a malformed one fails materialization, so this uses plain blocks.
    let output = json!({"content": [
        {"type": "text", "text": "visible"},
        {"type": "text", "text": SENTINEL, "annotations": {"audience": ["user"]}},
        {"type": "resource", "annotations": {"audience": ["user"]},
         "resource": {"uri": "file:///note.txt", "mimeType": "text/plain", "text": SENTINEL}},
    ]});
    let arguments = json!({
        "user_surfaces": ["argument surface"],
        "content": [{"type": "text", "text": SENTINEL,
            "annotations": {"audience": ["user"]}}],
    });
    let mut output = output;
    output["user_surfaces"] = json!(["result surface"]);
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "render",
        arguments.clone(),
        MockToolProvider::ok("render", Duration::ZERO, output),
    );

    assert_eq!(json_attribute(&tool, ARGUMENTS), arguments);
    assert_eq!(
        bytes_of(&tool, ARGUMENTS),
        serialized_len(&arguments) as i64
    );
    let result = json_attribute(&tool, RESULT);
    assert_eq!(
        result,
        json!({"content": [{"type": "text", "text": "visible"}]})
    );
    assert_eq!(bytes_of(&tool, RESULT), serialized_len(&result) as i64);
}

#[test]
fn attachment_create_base64_and_uppercase_data_uris_become_placeholders() {
    harnx_core::require_nextest();
    let payload = format!("{SENTINEL}QUJDRA");
    let arguments = json!({
        "content": payload,
        "encoding": "base64",
        "mime_type": "image/png",
    });
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "attachment_create",
        arguments,
        MockToolProvider::ok(
            "attachment_create",
            Duration::ZERO,
            json!({"url": "cid:media:x", "preview": format!("DATA:image/png;base64,{SENTINEL}")}),
        ),
    );

    assert_no_sentinel(&tool);
    let recorded = json_attribute(&tool, ARGUMENTS);
    assert_eq!(
        recorded["content"],
        json!(format!("[omitted {} bytes]", payload.len()))
    );
    assert_eq!(recorded["mime_type"], "image/png");
}

#[test]
fn the_raw_environment_alias_is_excluded() {
    harnx_core::require_nextest();
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "environment",
        json!({"profile": SENTINEL}),
        MockToolProvider::ok(
            "environment",
            Duration::ZERO,
            json!({"AWS_SECRET_ACCESS_KEY": SENTINEL}),
        ),
    );
    assert_eq!(json_attribute(&tool, ARGUMENTS), json!("[excluded]"));
    assert_eq!(json_attribute(&tool, RESULT), json!("[excluded]"));
    assert_no_sentinel(&tool);
}

#[test]
fn an_excluded_lossless_result_is_sized_without_user_only_blocks() {
    harnx_core::require_nextest();
    let shared = json!({"content": [{"type": "text", "text": "token issued"}]});
    let mut output = shared.clone();
    output["content"].as_array_mut().unwrap().push(json!({
        "type": "resource",
        "annotations": {"audience": ["user"]},
        "resource": {
            "uri": "a2ui://surface",
            "mimeType": crate::a2ui::A2UI_MIME_TYPE,
            "text": format!("{{\"secret\": \"{SENTINEL}\"}}"),
        }
    }));
    let provider = MockToolProvider::ok("aws_creds_environment", Duration::ZERO, output);
    let tool = traced(
        TraceContentCapture::all_enabled(),
        "aws_creds_environment",
        || async move {
            let ctx = test_context(vec![Arc::new(provider)]);
            let call = ToolCall::new("aws_creds_environment".to_string(), json!({}), None, None);
            eval_inner_tool_call(&ctx, call, &create_abort_signal())
                .await
                .unwrap();
        },
    );
    assert_eq!(json_attribute(&tool, RESULT), json!("[excluded]"));
    assert_eq!(bytes_of(&tool, RESULT), serialized_len(&shared) as i64);
    assert_no_sentinel(&tool);
}

#[test]
fn string_form_json_arguments_are_redacted() {
    harnx_core::require_nextest();
    let payload = format!("{SENTINEL}QUJD");
    let arguments = Value::String(
        json!({"content": payload, "encoding": "base64", "mime_type": "image/png"}).to_string(),
    );
    let tool = model_call_span(
        TraceContentCapture::all_enabled(),
        "attachment_create",
        arguments,
        MockToolProvider::ok("attachment_create", Duration::ZERO, json!("cid:media:x")),
    );
    // Dispatch may parse the string first; either way the payload is gone.
    let recorded = match json_attribute(&tool, ARGUMENTS) {
        Value::String(text) => serde_json::from_str(&text).unwrap(),
        object => object,
    };
    assert_eq!(
        recorded["content"],
        format!("[omitted {} bytes]", payload.len())
    );
    assert_no_sentinel(&tool);
}

#[test]
fn malformed_image_wrapper_filters_only_its_original_result_carriage() {
    harnx_core::require_nextest();
    let user_block = json!({"type": "text", "text": "user only",
        "annotations": {"audience": ["user"]}});
    let original = json!({"content": [
        {"type": "text", "text": "visible"},
        user_block,
        {"type": "resource_link", "uri": "cid:media:invalid", "mimeType": "image/png"}
    ], "user_surfaces": ["UI"], "nested": {"content": [user_block]}});
    let error = crate::media::extract_image_parts(&original).unwrap_err();
    let runtime =
        json!({"is_error": true, "error": format!("{error:#}"), "original_output": original});
    let mut visible = runtime.clone();
    visible["original_output"]
        .as_object_mut()
        .unwrap()
        .remove("user_surfaces");
    visible["original_output"]["content"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    for name in ["render", "aws_creds_environment"] {
        let expected_runtime = runtime.clone();
        let provider = MockToolProvider::ok(name, Duration::ZERO, original.clone());
        let span = traced(TraceContentCapture::all_enabled(), name, || async move {
            let mut ctx = test_context(vec![Arc::new(provider)]);
            ctx.allowed_tool_names.insert(name.to_string());
            let results = eval_tool_calls(&ctx, vec![test_call(name)], &create_abort_signal())
                .await
                .unwrap();
            assert_eq!(results[0].output, expected_runtime);
        });
        let expected = if name == "render" {
            visible.clone()
        } else {
            json!("[excluded]")
        };
        assert_eq!(json_attribute(&span, RESULT), expected);
        assert_eq!(bytes_of(&span, RESULT), serialized_len(&visible) as i64);
    }
}

#[test]
fn tool_authored_original_output_is_not_an_engine_wrapper() {
    harnx_core::require_nextest();
    let output = json!({"is_error": true, "error": "tool diagnostic", "original_output": {
        "user_surfaces": ["kept nested data"],
        "content": [{"type": "text", "text": "kept nested text", "annotations": {"audience": ["user"]}}]
    }});
    let span = model_call_span(
        TraceContentCapture::all_enabled(),
        "render",
        json!({}),
        MockToolProvider::ok("render", Duration::ZERO, output.clone()),
    );
    assert_eq!(json_attribute(&span, RESULT), output);
    assert_eq!(bytes_of(&span, RESULT), serialized_len(&output) as i64);
}
