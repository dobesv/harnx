//! Projecting harnx messages, tool declarations and replies onto the GenAI
//! semconv JSON shapes.
//!
//! Provider-neutral projection, with known binary placeholders and named
//! credential-tool exclusions. Ordinary prose, keys, names and URLs stay intact.

use harnx_core::message::{
    Message, MessageContent, MessageContentPart, MessageContentToolCalls, MessageRole,
};
use harnx_core::tool::{ToolCall, ToolDeclaration, ToolResult};
use harnx_core::trace_capture::{
    omitted_placeholder, redact_model_value, redact_tool_arguments, serialized_len, split_data_uri,
    TraceContentCapture, EXCLUDED,
};
use serde_json::{json, Map, Value};

use super::Reply;

/// An attribute value and its serialized size before placeholders and
/// exclusion.
pub(super) struct Projection {
    pub(super) value: Value,
    pub(super) original_bytes: usize,
}

/// Builds one attribute value, tracking the size its placeholders hide.
struct Projector<'a> {
    capture: &'a TraceContentCapture,
    /// Serialized bytes of the replaced values minus their placeholders'.
    /// Negative when a placeholder is longer than what it replaced.
    hidden: i64,
}

impl<'a> Projector<'a> {
    fn new(capture: &'a TraceContentCapture) -> Self {
        Self { capture, hidden: 0 }
    }

    fn finish(self, value: Value) -> Projection {
        let shown = i64::try_from(serialized_len(&value)).unwrap_or(i64::MAX);
        let original = shown.saturating_add(self.hidden).max(0);
        Projection {
            value,
            original_bytes: usize::try_from(original).unwrap_or(usize::MAX),
        }
    }

    /// `placeholder` as a JSON string standing in for a value whose
    /// serialized form was `raw_bytes` long.
    fn hide(&mut self, raw_bytes: usize, placeholder: &str) -> Value {
        self.account(raw_bytes, serialized_len(placeholder));
        Value::String(placeholder.to_owned())
    }

    /// A tool's arguments or result, redacted, or [`EXCLUDED`] for a
    /// credential tool.
    // qual:allow(iosp) — Select argument/result policy and account for the selected projection once.
    fn tool_value(&mut self, tool_name: &str, value: &Value, arguments: bool) -> Value {
        if self.capture.is_excluded_tool(tool_name) {
            return self.hide(serialized_len(value), EXCLUDED);
        }
        let redacted = if arguments {
            redact_tool_arguments(value)
        } else {
            redact_model_value(value)
        };
        self.account(redacted.original_bytes, serialized_len(&redacted.value));
        redacted.value
    }

    /// Record that a value of `raw_bytes` is shown as `shown_bytes`.
    fn account(&mut self, raw_bytes: usize, shown_bytes: usize) {
        let raw = i64::try_from(raw_bytes).unwrap_or(i64::MAX);
        let shown = i64::try_from(shown_bytes).unwrap_or(i64::MAX);
        self.hidden = self.hidden.saturating_add(raw - shown);
    }

    /// Reasoning, then text, each only when non-empty.
    fn reply_parts(text: &str, thought: Option<&str>) -> Vec<Value> {
        let reasoning = thought.filter(|thought| !thought.is_empty());
        let text = Some(text).filter(|text| !text.is_empty());
        let mut parts = Vec::new();
        if let Some(thought) = reasoning {
            parts.push(text_part("reasoning", thought));
        }
        if let Some(text) = text {
            parts.push(text_part("text", text));
        }
        parts
    }

    fn content_parts(&mut self, content: &MessageContent) -> Vec<Value> {
        match content {
            MessageContent::Text(text) => vec![text_part("text", text)],
            MessageContent::Array(parts) => parts.iter().map(|part| self.part(part)).collect(),
            // Tool rounds expand into several messages; see `tool_rounds`.
            MessageContent::ToolCalls(_) => Vec::new(),
        }
    }

    fn part(&mut self, part: &MessageContentPart) -> Value {
        match part {
            MessageContentPart::Text { text } => text_part("text", text),
            MessageContentPart::ImageUrl { image_url } => self.image(&image_url.url),
        }
    }

    /// A `blob` part with a placeholder for an inline `data:` image, or a
    /// `uri` part for an image the request refers to.
    fn image(&mut self, url: &str) -> Value {
        match split_data_uri(url) {
            Some((mime_type, payload)) => {
                let content =
                    self.hide(serialized_len(payload), &omitted_placeholder(payload.len()));
                let mut part = json!({"type": "blob", "modality": "image", "content": content});
                if let Some(mime_type) = mime_type {
                    part["mime_type"] = mime_type.into();
                }
                part
            }
            None => json!({"type": "uri", "modality": "image", "uri": url}),
        }
    }

    fn tool_call(&mut self, call: &ToolCall) -> Value {
        let mut part = Map::new();
        part.insert("type".into(), "tool_call".into());
        if let Some(id) = &call.id {
            part.insert("id".into(), id.as_str().into());
        }
        part.insert("name".into(), call.name.as_str().into());
        let arguments = self.tool_value(&call.name, &call.arguments, true);
        part.insert("arguments".into(), arguments);
        if let Some(signature) = &call.thought_signature {
            let placeholder = omitted_placeholder(signature.len());
            let hidden = self.hide(serialized_len(signature.as_str()), &placeholder);
            part.insert("thought_signature".into(), hidden);
        }
        Value::Object(part)
    }

    fn tool_response(&mut self, result: &ToolResult) -> Value {
        let mut part = Map::new();
        part.insert("type".into(), "tool_call_response".into());
        if let Some(id) = &result.call.id {
            part.insert("id".into(), id.as_str().into());
        }
        let mut output = result.output.clone();
        crate::a2ui::strip_user_audience_resources(&mut output);
        let response = self.tool_value(&result.call.name, &output, false);
        part.insert("response".into(), response);
        Value::Object(part)
    }

    /// The assistant message issuing `results`' calls, then the `tool`
    /// message carrying their responses and any images they returned. An
    /// excluded tool's images are left out with the rest of its result.
    // qual:allow(iosp) — Assemble one round in wire order, omitting images only for excluded tools.
    fn round(&mut self, text: &str, thought: Option<&str>, results: &[ToolResult]) -> [Value; 2] {
        let mut calls = Self::reply_parts(text, thought);
        calls.extend(results.iter().map(|result| self.tool_call(&result.call)));
        let mut responses: Vec<Value> = results
            .iter()
            .map(|result| self.tool_response(result))
            .collect();
        for result in results {
            // The prepared request carries every image in a result's
            // content, whatever the audience of its block. Some providers'
            // wire formats then drop image parts, so a recorded image isn't
            // proof the provider sent it.
            if !self.capture.is_excluded_tool(&result.call.name) {
                responses.extend(result.images().map(|image| self.part(image)));
            }
        }
        [
            chat_message("assistant", calls),
            chat_message("tool", responses),
        ]
    }

    /// Recorded rounds when their counts add up to the results, otherwise
    /// one round with everything in stored order.
    fn tool_rounds(&mut self, calls: &MessageContentToolCalls, out: &mut Vec<Value>) {
        if !calls.has_consistent_rounds() {
            let text = calls.text.as_str();
            out.extend(self.round(text, calls.thought.as_deref(), &calls.tool_results));
            return;
        }
        let mut results = calls.tool_results.as_slice();
        for round in &calls.rounds {
            let (now, rest) = results.split_at(round.tool_count);
            out.extend(self.round(&round.text, round.thought.as_deref(), now));
            results = rest;
        }
    }

    fn push_message(&mut self, message: &Message, out: &mut Vec<Value>) {
        match &message.content {
            MessageContent::ToolCalls(calls) => self.tool_rounds(calls, out),
            content => {
                let parts = self.content_parts(content);
                out.push(chat_message(role_name(message.role), parts));
            }
        }
    }
}

/// `gen_ai.system_instructions` from the leading system messages (`None`
/// when there are none) and `gen_ai.input.messages` from the rest.
pub(super) fn input(
    capture: &TraceContentCapture,
    messages: &[Message],
) -> (Option<Projection>, Projection) {
    let leading = messages
        .iter()
        .take_while(|message| message.role.is_system())
        .count();
    let (system, rest) = messages.split_at(leading);
    let instructions = (!system.is_empty()).then(|| {
        let mut projector = Projector::new(capture);
        let mut parts = Vec::new();
        for message in system {
            parts.extend(projector.content_parts(&message.content));
        }
        projector.finish(Value::Array(parts))
    });
    let mut projector = Projector::new(capture);
    let mut projected = Vec::new();
    for message in rest {
        projector.push_message(message, &mut projected);
    }
    (instructions, projector.finish(Value::Array(projected)))
}

/// `gen_ai.output.messages`: one assistant message with the reply's
/// reasoning, text and tool calls.
pub(super) fn output(capture: &TraceContentCapture, reply: &Reply<'_>) -> Projection {
    let mut projector = Projector::new(capture);
    let mut parts = Projector::reply_parts(reply.text, reply.thought);
    parts.extend(
        reply
            .tool_calls
            .iter()
            .map(|call| projector.tool_call(call)),
    );
    projector.finish(Value::Array(vec![chat_message("assistant", parts)]))
}

/// Tool definitions as offered to the model; only size-based shrinking applies.
pub(super) fn tool_definitions(declarations: &[ToolDeclaration]) -> Projection {
    let value = Value::Array(
        declarations
            .iter()
            .map(|declaration| {
                json!({
                    "type": "function",
                    "name": declaration.name,
                    "description": declaration.description,
                    "parameters": declaration.parameters.as_value(),
                })
            })
            .collect(),
    );
    let original_bytes = serialized_len(&value);
    Projection {
        value,
        original_bytes,
    }
}

fn text_part(kind: &str, content: &str) -> Value {
    json!({"type": kind, "content": content})
}

fn chat_message(role: &str, parts: Vec<Value>) -> Value {
    json!({"role": role, "parts": parts})
}

fn role_name(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::Assistant => "assistant",
        MessageRole::User => "user",
        MessageRole::Tool => "tool",
    }
}
