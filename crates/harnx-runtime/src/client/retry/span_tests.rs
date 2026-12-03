//! The tracing a logical call exports through the production retry wrapper.
use super::{
    tests::{input_with_attempts, make_config},
    *,
};
use crate::client::TestStateGuard;
use crate::test_utils::{MockClient, MockTurnBuilder};
use harnx_core::{abort::create_abort_signal, error::LlmError};
use harnx_engine::llm_call::{with_purpose, LlmCallPurpose};
use opentelemetry::{KeyValue, Value};
use opentelemetry_sdk::trace::SpanData;

fn attribute<'a>(span: &'a SpanData, key: &str) -> Option<&'a Value> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| &attribute.value)
}

fn has(span: &SpanData, key: &'static str, value: impl Into<Value>) -> bool {
    span.attributes.contains(&KeyValue::new(key, value))
}

#[test]
fn retried_call_exports_one_call_span_with_numbered_attempts() {
    harnx_core::require_nextest();
    let spans = harnx_telemetry::collect_test_spans(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime should build")
            .block_on(async {
                let rate_limited: anyhow::Error = LlmError {
                    status: 429,
                    message: "Rate limit exceeded".into(),
                    retry_after: None,
                }
                .into();
                let mock = Arc::new(
                    MockClient::builder()
                        .error_on_stream(rate_limited)
                        .add_turn(MockTurnBuilder::new().add_text_chunk("done").build())
                        .build(),
                );
                let _guard = TestStateGuard::new(Some(mock)).await;
                let config = make_config();
                let mut input = input_with_attempts(&config, 2);
                with_purpose(
                    LlmCallPurpose::COMPACTION,
                    call_with_retry_and_fallback(&mut input, &config, create_abort_signal()),
                )
                .await
                .expect("the retry succeeds");
            });
    });

    let calls: Vec<_> = spans.iter().filter(|s| s.name == "llm_call").collect();
    assert_eq!(calls.len(), 1, "one logical call: {spans:#?}");
    let call = calls[0];
    assert!(has(call, "harnx.llm.call.attempts", 2_i64));
    assert!(has(call, "harnx.llm.outcome", "ok"));
    assert!(has(call, "harnx.llm.call.purpose", "compaction"));
    assert!(has(call, "harnx.agent.name", "provider-switch-test"));

    // Request spans export under the GenAI name `chat {model}`.
    let mut requests: Vec<_> = spans
        .iter()
        .filter(|s| has(s, "gen_ai.operation.name", "chat"))
        .collect();
    requests.sort_by_key(|s| s.start_time);
    assert_eq!(requests.len(), 2);
    for (index, (request, outcome)) in requests.iter().zip(["error", "ok"]).enumerate() {
        assert_eq!(request.parent_span_id, call.span_context.span_id());
        assert!(
            request.name.starts_with("chat"),
            "unexpected request span name {:?}",
            request.name
        );
        assert_eq!(
            attribute(request, "harnx.llm.call.id"),
            attribute(call, "harnx.llm.call.id")
        );
        assert!(has(request, "harnx.llm.attempt", index as i64 + 1));
        assert!(has(request, "harnx.llm.outcome", outcome));
        assert!(has(request, "harnx.llm.call.purpose", "compaction"));
    }
}
