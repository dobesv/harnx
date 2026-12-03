//! Projecting harnx messages, tool declarations and replies onto the GenAI
//! semconv JSON shapes.
//!
//! The projection is provider-neutral: it records what the request carried,
//! not any one provider's wire format. Inline binary data (`data:` images,
//! the payload of `data:` URIs inside text and tool definitions, tool-call
//! thought signatures)
//! and the arguments and results of credential tools are replaced by
//! placeholders as the value is built, and tool values go through [`redact_model_value`],
//! which applies the same binary-data rules as the `execute_tool` span. The
//! span shows what the model received: plain user-audience blocks stay,
//! because the provider request serializes the whole tool output, and only
//! user-addressed A2UI resources (moved to `user_surfaces` before the model
//! sees the output) are left out. An excluded tool's images are left out.
//! The projector keeps count of how many bytes the replaced values would
//! have added, so `harnx.<attr>.bytes` still reports the size before any
//! replacement (but never counts content the model didn't receive).

use harnx_core::message::{
    Message, MessageContent, MessageContentPart, MessageContentToolCalls, MessageRole,
};
use harnx_core::tool::{ToolCall, ToolDeclaration, ToolResult};
use harnx_core::trace_capture::{
    model_visible_len, omitted_placeholder, redact_data_uris, redact_model_value,
    redact_url_data_uris, serialized_len, split_data_uri, visit_schema_text, walk_data_uri_string,
    walk_data_uris, DataUriRules, TraceContentCapture, EXCLUDED,
};
use serde_json::{json, Map, Value};
use std::borrow::Cow;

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
    /// Text the caller already redacted, recorded as is wherever a text
    /// part holds it; see [`super::TraceInput::Redacted`].
    redacted: Option<&'a str>,
    /// Serialized bytes of the replaced values minus their placeholders'.
    /// Negative when a placeholder is longer than what it replaced.
    hidden: i64,
}

impl<'a> Projector<'a> {
    fn new(capture: &'a TraceContentCapture) -> Self {
        Self {
            capture,
            redacted: None,
            hidden: 0,
        }
    }

    fn with_redacted(mut self, redacted: Option<&'a str>) -> Self {
        self.redacted = redacted.filter(|redacted| !redacted.is_empty());
        self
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
    fn tool_value(&mut self, tool_name: &str, value: &Value) -> Value {
        if self.capture.is_excluded_tool(tool_name) {
            return self.hide(model_visible_len(value), EXCLUDED);
        }
        let redacted = redact_model_value(value);
        self.account(redacted.original_bytes, serialized_len(&redacted.value));
        redacted.value
    }

    /// Record that a value of `raw_bytes` is shown as `shown_bytes`.
    fn account(&mut self, raw_bytes: usize, shown_bytes: usize) {
        let raw = i64::try_from(raw_bytes).unwrap_or(i64::MAX);
        let shown = i64::try_from(shown_bytes).unwrap_or(i64::MAX);
        self.hidden = self.hidden.saturating_add(raw - shown);
    }

    /// A `{type, content}` text part, with the payload run of each `data:`
    /// URI found in `content` replaced; a URI's metadata and the text after
    /// its payload run stay.
    fn text_part(&mut self, kind: &str, content: &str) -> Value {
        let redacted = self.redact_text(content);
        if redacted.len() != content.len() {
            self.account(serialized_len(content), serialized_len(redacted.as_ref()));
        }
        text_part(kind, &redacted)
    }

    /// `content` with its `data:` URI payloads replaced, except inside the
    /// caller's already-redacted block, which is kept as is. The text on
    /// either side of the block is searched on its own.
    fn redact_text<'c>(&self, content: &'c str) -> Cow<'c, str> {
        let split = self.redacted.and_then(|redacted| {
            let (before, after) = content.split_once(redacted)?;
            Some((before, redacted, after))
        });
        let Some((before, redacted, after)) = split else {
            return redact_data_uris(content);
        };
        match (redact_data_uris(before), redact_data_uris(after)) {
            (Cow::Borrowed(_), Cow::Borrowed(_)) => Cow::Borrowed(content),
            (before, after) => Cow::Owned(format!("{before}{redacted}{after}")),
        }
    }

    /// Reasoning, then text, each only when non-empty.
    fn reply_parts(&mut self, text: &str, thought: Option<&str>) -> Vec<Value> {
        let reasoning = thought.filter(|thought| !thought.is_empty());
        let text = Some(text).filter(|text| !text.is_empty());
        let mut parts = Vec::new();
        if let Some(thought) = reasoning {
            parts.push(self.text_part("reasoning", thought));
        }
        if let Some(text) = text {
            parts.push(self.text_part("text", text));
        }
        parts
    }

    fn content_parts(&mut self, content: &MessageContent) -> Vec<Value> {
        match content {
            MessageContent::Text(text) => vec![self.text_part("text", text)],
            MessageContent::Array(parts) => parts.iter().map(|part| self.part(part)).collect(),
            // Tool rounds expand into several messages; see `tool_rounds`.
            MessageContent::ToolCalls(_) => Vec::new(),
        }
    }

    fn part(&mut self, part: &MessageContentPart) -> Value {
        match part {
            MessageContentPart::Text { text } => self.text_part("text", text),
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
            // A URL can carry a `data:` URI in its query, for example.
            None => {
                let uri = redact_url_data_uris(url);
                if let Cow::Owned(redacted) = &uri {
                    self.account(serialized_len(url), serialized_len(redacted));
                }
                json!({"type": "uri", "modality": "image", "uri": uri})
            }
        }
    }

    fn tool_call(&mut self, call: &ToolCall) -> Value {
        let mut part = Map::new();
        part.insert("type".into(), "tool_call".into());
        if let Some(id) = &call.id {
            part.insert("id".into(), id.as_str().into());
        }
        part.insert("name".into(), call.name.as_str().into());
        let arguments = self.tool_value(&call.name, &call.arguments);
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
        let response = self.tool_value(&result.call.name, &result.output);
        part.insert("response".into(), response);
        Value::Object(part)
    }

    /// The assistant message issuing `results`' calls, then the `tool`
    /// message carrying their responses and any images they returned. An
    /// excluded tool's images are left out with the rest of its result.
    fn round(&mut self, text: &str, thought: Option<&str>, results: &[ToolResult]) -> [Value; 2] {
        let mut calls = self.reply_parts(text, thought);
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
            // A plain tool-role message names no tool, so it can't be checked
            // against the exclusion list; it's shown as excluded.
            content if message.role == MessageRole::Tool => {
                let parts = Value::Array(self.content_parts(content));
                let shown = vec![text_part("text", EXCLUDED)];
                self.account(serialized_len(&parts), serialized_len(&shown));
                out.push(chat_message("tool", shown));
            }
            content => {
                let parts = self.content_parts(content);
                out.push(chat_message(role_name(message.role), parts));
            }
        }
    }
}

/// `gen_ai.system_instructions` from the leading system messages (`None`
/// when there are none) and `gen_ai.input.messages` from the rest.
/// `redacted` is a block of text the caller already redacted; see
/// [`super::TraceInput::Redacted`].
pub(super) fn input(
    capture: &TraceContentCapture,
    messages: &[Message],
    redacted: Option<&str>,
) -> (Option<Projection>, Projection) {
    let leading = messages
        .iter()
        .take_while(|message| message.role.is_system())
        .count();
    let (system, rest) = messages.split_at(leading);
    let instructions = (!system.is_empty()).then(|| {
        let mut projector = Projector::new(capture).with_redacted(redacted);
        let mut parts = Vec::new();
        for message in system {
            parts.extend(projector.content_parts(&message.content));
        }
        projector.finish(Value::Array(parts))
    });
    let mut projector = Projector::new(capture).with_redacted(redacted);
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
    let mut parts = projector.reply_parts(reply.text, reply.thought);
    parts.extend(
        reply
            .tool_calls
            .iter()
            .map(|call| projector.tool_call(call)),
    );
    projector.finish(Value::Array(vec![chat_message("assistant", parts)]))
}

/// `gen_ai.tool.definitions`, in the order the request offered them, with
/// the payload of each `data:` URI in a name, description or schema text
/// replaced; see [`redact_definition`].
pub(super) fn tool_definitions(declarations: &[ToolDeclaration]) -> Projection {
    let mut value = Value::Array(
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
    if let Value::Array(definitions) = &mut value {
        definitions.iter_mut().for_each(redact_definition);
    }
    Projection {
        value,
        original_bytes,
    }
}

/// Replace the `data:` URI payloads in a tool definition's name and
/// description and in the prose strings of its schema (descriptions,
/// titles, defaults, examples). A payload anywhere else in the schema, such
/// as a property name or an `enum` literal, can't be replaced without
/// renaming a field or making two literals equal, so the whole schema is
/// withheld instead: `parameters` becomes `null`.
fn redact_definition(definition: &mut Value) {
    let Some(fields) = definition.as_object_mut() else {
        return;
    };
    for field in ["name", "description"] {
        if let Some(Value::String(text)) = fields.get_mut(field) {
            walk_data_uri_string(text, &DefinitionRules);
        }
    }
    let Some(parameters) = fields.get_mut("parameters") else {
        return;
    };
    visit_schema_text(parameters, &mut |text| {
        walk_data_uri_string(text, &DefinitionRules);
    });
    // Whatever the walk would still change is outside the prose strings.
    if walk_data_uris(&mut parameters.clone(), &DefinitionRules) {
        *parameters = Value::Null;
    }
}

/// Redaction for tool definitions: only `data:` URI payloads. A schema's
/// `blob` or `base64` property is a field name, not inline data, so binary
/// fields are left alone.
struct DefinitionRules;

impl DataUriRules for DefinitionRules {
    fn text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        redact_data_uris(text)
    }

    fn fields(&self, _map: &mut Map<String, Value>) -> bool {
        false
    }

    fn ambiguous(&self, text: &str, _parsed: Value) -> String {
        omitted_placeholder(text.len())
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
