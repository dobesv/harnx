//! `trace_capture::record_content` writes an attribute and its companions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use harnx_core::trace_capture::{
    attr, omitted_placeholder, record_content, record_value, serialized_len, shrink, ShrinkPolicy,
    EXCLUDED,
};
use serde_json::{json, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::Subscriber;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

#[derive(Debug, Clone, PartialEq)]
enum Recorded {
    Str(String),
    Bool(bool),
    I64(i64),
}

type Fields = Arc<Mutex<HashMap<String, Recorded>>>;

struct FieldCapture(Fields);

struct FieldVisitor<'a>(&'a mut HashMap<String, Recorded>);

impl Visit for FieldVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0
            .insert(field.name().to_owned(), Recorded::Str(value.to_owned()));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0
            .insert(field.name().to_owned(), Recorded::Bool(value));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().to_owned(), Recorded::I64(value));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), Recorded::Str(format!("{value:?}")));
    }
}

impl<S: Subscriber> Layer<S> for FieldCapture {
    fn on_new_span(&self, attrs: &Attributes<'_>, _: &Id, _: Context<'_, S>) {
        attrs.record(&mut FieldVisitor(&mut self.0.lock().unwrap()));
    }
    fn on_record(&self, _: &Id, values: &Record<'_>, _: Context<'_, S>) {
        values.record(&mut FieldVisitor(&mut self.0.lock().unwrap()));
    }
}

fn capture(test: impl FnOnce()) -> HashMap<String, Recorded> {
    let fields = Fields::default();
    let subscriber = tracing_subscriber::registry().with(FieldCapture(fields.clone()));
    tracing::subscriber::with_default(subscriber, test);
    let fields = fields.lock().unwrap().clone();
    fields
}

fn json_field(fields: &HashMap<String, Recorded>, name: &str) -> Value {
    match &fields[name] {
        Recorded::Str(json) => serde_json::from_str(json).expect("attribute is JSON"),
        other => panic!("{name} is {other:?}"),
    }
}

#[test]
fn records_the_attribute_and_its_companions() {
    let history: Vec<Value> = (0..50)
        .map(|i| json!({"role": "user", "parts": [{"type": "text", "content": format!("{i}: {}", "x".repeat(600))}]}))
        .collect();
    let value = Value::Array(history);
    let original = serialized_len(&value);
    let fields = capture(|| {
        let span = tracing::info_span!(
            "llm_request",
            gen_ai.input.messages = tracing::field::Empty,
            harnx.gen_ai.input.messages.bytes = tracing::field::Empty,
            harnx.gen_ai.input.messages.truncated = tracing::field::Empty,
            harnx.gen_ai.input.messages.omitted = tracing::field::Empty,
        );
        record_value(&span, attr::INPUT_MESSAGES, value, original, 4096);
    });
    let recorded = json_field(&fields, "gen_ai.input.messages");
    let kept = recorded.as_array().unwrap().len();
    assert!(kept > 0 && kept < 50);
    assert_eq!(
        fields["harnx.gen_ai.input.messages.bytes"],
        Recorded::I64(original as i64)
    );
    assert_eq!(
        fields["harnx.gen_ai.input.messages.truncated"],
        Recorded::Bool(true)
    );
    assert_eq!(
        fields["harnx.gen_ai.input.messages.omitted"],
        Recorded::I64(50 - kept as i64)
    );
}

#[test]
fn untouched_content_has_no_omitted_count() {
    let fields = capture(|| {
        let span = tracing::info_span!(
            "tool_call",
            gen_ai.tool.call.arguments = tracing::field::Empty,
            harnx.gen_ai.tool.call.arguments.bytes = tracing::field::Empty,
            harnx.gen_ai.tool.call.arguments.truncated = tracing::field::Empty,
            harnx.gen_ai.tool.call.arguments.omitted = tracing::field::Empty,
        );
        let arguments = json!({"command": "ls"});
        let original = serialized_len(&arguments);
        let shrunk = shrink(arguments, ShrinkPolicy::ToolValue, 1024);
        record_content(&span, attr::TOOL_CALL_ARGUMENTS, original, &shrunk);
    });
    assert_eq!(
        json_field(&fields, "gen_ai.tool.call.arguments"),
        json!({"command": "ls"})
    );
    assert_eq!(
        fields["harnx.gen_ai.tool.call.arguments.bytes"],
        Recorded::I64(16)
    );
    assert_eq!(
        fields["harnx.gen_ai.tool.call.arguments.truncated"],
        Recorded::Bool(false)
    );
    assert!(!fields.contains_key("harnx.gen_ai.tool.call.arguments.omitted"));
}

/// A caller redacts first (image placeholder, excluded tool), measures the
/// value before redacting, and the shrinker only sees the redacted value.
#[test]
fn bytes_reports_the_size_before_redaction() {
    let image = format!("data:image/png;base64,{}", "A".repeat(300_000));
    let secret = "SENTINEL-SECRET";
    let call = |arguments: Value| json!({"type": "tool_call", "id": "c1", "name": "aws_creds_environment", "arguments": arguments});
    let response =
        |value: Value| json!({"type": "tool_call_response", "id": "c1", "response": value});
    let old_turn = |i: usize| json!({"role": "user", "parts": [{"type": "text", "content": format!("{i} {}", "y".repeat(2000))}]});

    let mut original: Vec<Value> = (0..20).map(old_turn).collect();
    original.push(json!({"role": "user", "parts": [{"type": "uri", "uri": image}]}));
    original.push(json!({"role": "assistant", "parts": [call(json!({"profile": secret}))]}));
    original.push(
        json!({"role": "tool", "parts": [response(json!({"AWS_SECRET_ACCESS_KEY": secret}))]}),
    );
    let original = Value::Array(original);
    let original_bytes = serialized_len(&original);

    let mut redacted: Vec<Value> = (0..20).map(old_turn).collect();
    redacted.push(json!({"role": "user", "parts": [{
        "type": "blob", "modality": "image", "mime_type": "image/png",
        "content": omitted_placeholder(image.len()),
    }]}));
    redacted.push(json!({"role": "assistant", "parts": [call(json!(EXCLUDED))]}));
    redacted.push(json!({"role": "tool", "parts": [response(json!(EXCLUDED))]}));
    let redacted = Value::Array(redacted);

    let fields = capture(|| {
        let span = tracing::info_span!(
            "llm_request",
            gen_ai.input.messages = tracing::field::Empty,
            harnx.gen_ai.input.messages.bytes = tracing::field::Empty,
            harnx.gen_ai.input.messages.truncated = tracing::field::Empty,
            harnx.gen_ai.input.messages.omitted = tracing::field::Empty,
        );
        record_value(&span, attr::INPUT_MESSAGES, redacted, original_bytes, 4096);
    });
    let recorded = json_field(&fields, "gen_ai.input.messages");
    let kept = recorded.as_array().unwrap();
    let Recorded::Str(text) = &fields["gen_ai.input.messages"] else {
        unreachable!()
    };
    assert!(!text.contains(secret));
    assert!(text.len() <= 4096);
    assert_eq!(
        fields["harnx.gen_ai.input.messages.bytes"],
        Recorded::I64(original_bytes as i64)
    );
    assert_eq!(
        fields["harnx.gen_ai.input.messages.truncated"],
        Recorded::Bool(true)
    );
    assert_eq!(
        fields["harnx.gen_ai.input.messages.omitted"],
        Recorded::I64(23 - kept.len() as i64)
    );
    // The newest messages survive: placeholder, excluded call and response.
    assert_eq!(kept[kept.len() - 3]["parts"][0]["type"], "blob");
    assert_eq!(kept[kept.len() - 2]["parts"][0]["arguments"], EXCLUDED);
    assert_eq!(kept[kept.len() - 1]["parts"][0]["response"], EXCLUDED);
}

#[test]
fn a_disabled_span_records_nothing() {
    let span = tracing::Span::none();
    record_value(&span, attr::TOOL_CALL_RESULT, json!("x"), 3, 1024);
    assert!(span.is_disabled());
}
