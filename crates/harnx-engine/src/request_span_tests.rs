use crate::chat_completions::chat_completions_streaming_with_data;
use crate::llm_call::{LlmCallPurpose, LlmCallScope};
use crate::request_span::{outcome, ReportedUsage, RequestSpan};
use harnx_client::{
    ChatCompletionsData, ClientCallContext, Model, ModelData, SseHandler, StreamingUsage,
};
use harnx_core::abort::create_abort_signal;
use harnx_runtime::test_utils::{MockClient, MockTurnBuilder};
use opentelemetry::{KeyValue, Value};
use opentelemetry_sdk::trace::SpanData;
use std::future::Future;
use std::sync::Arc;
use tokio::sync::mpsc::unbounded_channel;
use tokio::sync::Notify;

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime should build")
        .block_on(future)
}

/// $3 / $15 per million input / output tokens, $0.30 cache reads and $3.75
/// cache writes.
fn priced_model() -> Model {
    let data: ModelData = serde_json::from_value(serde_json::json!({
        "name": "priced-model",
        "input_price": 3.0,
        "output_price": 15.0,
        "cache_read_price": 0.3,
        "cache_write_price": 3.75,
    }))
    .expect("test model data should parse");
    Model::from_config("mock", &[data])
        .into_iter()
        .next()
        .expect("test model should exist")
}

fn reported_usage() -> StreamingUsage {
    StreamingUsage {
        input_tokens: Some(1_000_000),
        output_tokens: Some(100_000),
        cached_tokens: Some(200_000),
        cache_write_tokens: Some(100_000),
    }
}

fn streaming_data() -> ChatCompletionsData {
    ChatCompletionsData {
        messages: Vec::new(),
        temperature: None,
        top_p: None,
        functions: None,
        stream: true,
        attachments_dir: None,
    }
}

const CONTEXT: ClientCallContext<'static> = ClientCallContext {
    user_agent: None,
    dry_run: false,
};

async fn stream(client: &MockClient) -> anyhow::Result<()> {
    let (tx, _rx) = unbounded_channel();
    let mut handler = SseHandler::new(tx, create_abort_signal());
    chat_completions_streaming_with_data(client, streaming_data(), &mut handler, &CONTEXT).await
}

fn named<'a>(spans: &'a [SpanData], name: &str) -> &'a SpanData {
    spans
        .iter()
        .find(|span| span.name == name)
        .unwrap_or_else(|| panic!("no {name} span in {spans:#?}"))
}

fn attribute<'a>(span: &'a SpanData, key: &str) -> Option<&'a Value> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| &attribute.value)
}

fn assert_attribute(span: &SpanData, key: &'static str, value: impl Into<Value>) {
    let expected = KeyValue::new(key, value);
    assert!(
        span.attributes.contains(&expected),
        "expected {expected:?} in {:#?}",
        span.attributes
    );
}

#[test]
fn streamed_request_records_usage_cost_and_call_identity() {
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        block_on(async {
            let client = MockClient::builder()
                .model(priced_model())
                .add_turn(
                    MockTurnBuilder::new()
                        .add_text_chunk("hello")
                        .add_usage(reported_usage())
                        .build(),
                )
                .build();
            let call = LlmCallScope::new(
                LlmCallPurpose::TITLE,
                Some("abc123".into()),
                Some("coder".into()),
            );
            call.run(stream(&client)).await.expect("stream succeeds");
            call.finish(Some("mock:priced-model"), None, false);
        });
    });

    let request = named(&spans, "chat priced-model");
    let call = named(&spans, "llm_call");
    assert_eq!(request.parent_span_id, call.span_context.span_id());
    assert_eq!(
        attribute(request, "harnx.llm.call.id"),
        attribute(call, "harnx.llm.call.id")
    );
    for (key, value) in [
        ("harnx.llm.call.purpose", "title"),
        ("harnx.session.id", "abc123"),
        ("harnx.agent.name", "coder"),
        ("harnx.llm.outcome", "ok"),
        ("harnx.gen_ai.cost.status", "priced"),
        ("harnx.gen_ai.model.id", "mock:priced-model"),
    ] {
        assert_attribute(request, key, value);
    }
    assert_attribute(request, "harnx.llm.attempt", 1_i64);
    assert_attribute(request, "harnx.llm.stream", true);
    assert_attribute(request, "harnx.gen_ai.usage.reported", true);
    assert_attribute(request, "gen_ai.usage.input_tokens", 1_000_000_i64);
    assert_attribute(request, "gen_ai.usage.cache_read.input_tokens", 200_000_i64);
    assert_attribute(
        request,
        "gen_ai.usage.cache_write.input_tokens",
        100_000_i64,
    );
    let Some(Value::F64(cost)) = attribute(request, "harnx.gen_ai.cost.usd") else {
        panic!("streamed request should record its cost");
    };
    assert!((cost - 4.035).abs() < 1e-12, "unexpected cost {cost}");
    assert!(attribute(request, "harnx.llm.time_to_first_output_ms").is_some());
    assert_attribute(call, "harnx.llm.call.attempts", 1_i64);
    assert_attribute(call, "harnx.llm.outcome", "ok");
}

#[test]
fn request_without_reported_usage_records_no_token_counts() {
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        block_on(async {
            let client = MockClient::builder()
                .model(priced_model())
                .add_turn(MockTurnBuilder::new().add_text_chunk("hello").build())
                .build();
            stream(&client).await.expect("stream succeeds");
        });
    });

    let request = named(&spans, "chat priced-model");
    assert_attribute(request, "harnx.gen_ai.usage.reported", false);
    assert_attribute(request, "harnx.gen_ai.cost.status", "no_usage");
    for key in [
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.output_tokens",
        "harnx.gen_ai.cost.usd",
        "harnx.llm.call.id",
    ] {
        assert!(attribute(request, key).is_none(), "unexpected {key}");
    }
}

#[test]
fn failed_stream_keeps_usage_reported_before_the_failure() {
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        block_on(async {
            let client = MockClient::builder()
                .model(priced_model())
                .add_turn(
                    MockTurnBuilder::new()
                        .add_usage(StreamingUsage {
                            input_tokens: Some(500),
                            ..Default::default()
                        })
                        .add_error(anyhow::anyhow!("upstream reset"))
                        .build(),
                )
                .build();
            stream(&client).await.expect_err("stream fails");
        });
    });

    let request = named(&spans, "chat priced-model");
    assert_attribute(request, "harnx.llm.outcome", "error");
    assert!(matches!(
        request.status,
        opentelemetry::trace::Status::Error { .. }
    ));
    assert_attribute(request, "gen_ai.usage.input_tokens", 500_i64);
    assert!(attribute(request, "gen_ai.usage.output_tokens").is_none());
    // Output never arrived, so the cost covers only the input.
    assert_attribute(request, "harnx.gen_ai.cost.status", "partial");
    assert!(attribute(request, "harnx.gen_ai.cost.usd").is_some());
}

#[test]
fn dropped_request_and_call_are_recorded_as_cancelled() {
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        block_on(async {
            let reached = Arc::new(Notify::new());
            let client = MockClient::builder()
                .model(priced_model())
                .add_turn(
                    MockTurnBuilder::new()
                        .add_usage(StreamingUsage {
                            input_tokens: Some(700),
                            ..Default::default()
                        })
                        .add_text_chunk("partial answer")
                        .add_gate(reached.clone(), Arc::new(Notify::new()))
                        .build(),
                )
                .build();
            let call = LlmCallScope::new(LlmCallPurpose::TURN, None, None);
            tokio::select! {
                _ = call.run(stream(&client)) => panic!("the gate is never released"),
                () = reached.notified() => {}
            }
            // The caller's future, and with it the call, is gone unfinished.
            drop(call);
        });
    });

    let request = named(&spans, "chat priced-model");
    assert_attribute(request, "harnx.llm.outcome", "cancelled");
    // Usage that arrived before the drop is kept.
    assert_attribute(request, "harnx.gen_ai.usage.reported", true);
    assert_attribute(request, "gen_ai.usage.input_tokens", 700_i64);
    assert_attribute(request, "harnx.gen_ai.cost.status", "partial");
    // So is the time the first text took to arrive.
    assert!(attribute(request, "harnx.llm.time_to_first_output_ms").is_some());
    let call = named(&spans, "llm_call");
    assert_attribute(call, "harnx.llm.outcome", "cancelled");
    assert_attribute(call, "harnx.llm.call.attempts", 1_i64);
}

#[test]
fn aborted_call_is_cancelled_not_failed() {
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        let call = LlmCallScope::new(LlmCallPurpose::TURN, None, None);
        call.finish(None, Some(&anyhow::anyhow!("interrupted")), true);
    });

    let call = named(&spans, "llm_call");
    assert_attribute(call, "harnx.llm.outcome", "cancelled");
    assert!(!matches!(
        call.status,
        opentelemetry::trace::Status::Error { .. }
    ));
}

/// A model of the client configured under `client_name`.
fn model_named(client_name: &str, model_name: &str) -> Model {
    let data: ModelData = serde_json::from_value(serde_json::json!({ "name": model_name }))
        .expect("test model data should parse");
    Model::from_config(client_name, &[data])
        .into_iter()
        .next()
        .expect("test model should exist")
}

/// Open and close one request span for `client` through the production
/// constructor.
fn request_spans(client: &dyn harnx_client::Client) -> Vec<SpanData> {
    harnx_telemetry::collect_test_spans(|| {
        RequestSpan::start(client, false).finish(outcome::OK, ReportedUsage::default(), None);
    })
}

#[test]
fn request_span_exports_the_provider_type_not_the_client_alias() {
    harnx_core::require_nextest();
    let mut config: harnx_core::provider_config::bedrock::BedrockConfig =
        serde_json::from_value(serde_json::json!({})).expect("bedrock config should parse");
    config.name = "aws-prod".into();
    let client = harnx_client::BedrockClient::from_config_for_test(
        config,
        model_named("aws-prod", "anthropic.claude-sonnet-4-5"),
    );

    let spans = request_spans(&client);

    let request = named(&spans, "chat anthropic.claude-sonnet-4-5");
    assert_attribute(request, "gen_ai.provider.name", "aws.bedrock");
    assert_attribute(request, "gen_ai.operation.name", "chat");
    assert_attribute(
        request,
        "gen_ai.request.model",
        "anthropic.claude-sonnet-4-5",
    );
    // `gen_ai.system` keeps the configured client name for compatibility.
    assert_attribute(request, "gen_ai.system", "aws-prod");
    assert_eq!(request.span_kind, opentelemetry::trace::SpanKind::Client);
    assert!(!spans.iter().any(|span| span.name == "llm_request"));
}

#[test]
fn request_span_maps_claude_to_the_anthropic_provider() {
    harnx_core::require_nextest();
    let mut config: harnx_core::provider_config::claude::ClaudeConfig =
        serde_json::from_value(serde_json::json!({})).expect("claude config should parse");
    config.name = "work-claude".into();
    let client = harnx_client::ClaudeClient::from_config_for_test(
        config,
        model_named("work-claude", "claude-sonnet-4-5"),
    );

    let spans = request_spans(&client);

    let request = named(&spans, "chat claude-sonnet-4-5");
    assert_attribute(request, "gen_ai.provider.name", "anthropic");
}

#[test]
fn request_span_without_a_known_provider_omits_the_attribute() {
    harnx_core::require_nextest();
    // MockClient keeps the `Client::provider_name` default.
    let client = MockClient::builder().model(model_named("mock", "")).build();

    let spans = request_spans(&client);

    // An empty model name leaves the bare operation as the span name.
    let request = named(&spans, "chat");
    assert!(attribute(request, "gen_ai.provider.name").is_none());
    assert_attribute(request, "gen_ai.system", "mock");
    assert_attribute(request, "gen_ai.operation.name", "chat");
}

#[test]
fn experiment_request_attempts_export_typed_assignment_without_changing_identity() {
    use harnx_core::agent_config::{ExperimentArm, ExperimentTelemetry};
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        block_on(async {
            let client = MockClient::builder()
                .model(priced_model())
                .add_turn(MockTurnBuilder::new().add_text_chunk("first").build())
                .add_turn(MockTurnBuilder::new().add_text_chunk("second").build())
                .build();
            let call = LlmCallScope::new_with_experiment(
                LlmCallPurpose::TURN,
                Some("session".into()),
                Some("coder".into()),
                Some(ExperimentTelemetry {
                    label: "trial".into(),
                    arm: ExperimentArm::Variant,
                    applied: true,
                }),
            );
            call.run(async {
                stream(&client).await.unwrap();
                stream(&client).await.unwrap();
            })
            .await;
            call.finish(Some("mock:priced-model"), None, false);
        });
    });
    let mut requests: Vec<_> = spans
        .iter()
        .filter(|s| s.name == "chat priced-model")
        .collect();
    requests.sort_by_key(|s| s.start_time);
    assert_eq!(requests.len(), 2);
    for (i, request) in requests.iter().enumerate() {
        assert_attribute(request, "harnx.experiment.label", "trial");
        assert_attribute(request, "harnx.experiment.arm", "variant");
        assert_attribute(request, "harnx.experiment.applied", true);
        assert_attribute(request, "harnx.llm.attempt", i as i64 + 1);
        assert_attribute(request, "harnx.agent.name", "coder");
        assert_attribute(request, "harnx.session.id", "session");
        assert_attribute(request, "harnx.gen_ai.model.id", "mock:priced-model");
    }
}
