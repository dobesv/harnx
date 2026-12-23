//! OpenAI Responses API (`/v1/responses`) request body builder.
//!
//! The Responses API is an alternative to `/v1/chat/completions` for models
//! that support reasoning effort + function tools (e.g., gpt-5.6-sol). The
//! wire shape differs significantly:
//!
//! - `input` array (not `messages`) with typed items: `message`, `function_call`,
//!   `function_call_output`.
//! - Reusable system guidance in the first developer input message on affected
//!   first-party models; legacy/custom endpoints retain top-level `instructions`.
//! - `max_output_tokens` (not `max_tokens`).
//! - Flat `tools` array: `{type:"function", name, description, parameters}` —
//!   no nested `function` wrapper like chat/completions.
//! - `store: false` hard default (server defaults to `true`).
//! - `include: ["reasoning.encrypted_content"]` for stateless reasoning replay.
//! - Tool calls round-trip as `function_call` output items followed by
//!   `function_call_output` items in the next user turn.
//!
//! This module provides `openai_build_responses_body` for constructing the
//! Responses request body from `ChatCompletionsData`, plus extraction,
//! reasoning replay, and streaming support.

use crate::*;
use anyhow::{bail, Context, Result};
use harnx_core::model::CacheAccounting;
use harnx_core::provider_config::openai::ResponsesInstructions;
use harnx_core::text::strip_think_tag;
use harnx_core::tool::ToolResult;

use serde_json::{json, Value};

pub(crate) mod instructions;

fn responses_tool_history_items(
    tool_results: Vec<ToolResult>,
    model: &Model,
    tool_call_ids: &mut crate::tool_call_id::ToolCallIdAllocator,
) -> Vec<Value> {
    let mut items = Vec::new();
    let compatible_content = tool_results.iter().find_map(|result| {
        result.call.compatible_signature(
            harnx_core::tool::ReasoningProtocol::OpenAiEncryptedReasoning,
            model.real_name(),
        )
    });
    if let Some(encrypted_content) = compatible_content {
        items.push(json!({
            "type": "reasoning",
            "encrypted_content": encrypted_content,
            "summary": [],
        }));
    }

    let correlation_ids: Vec<String> = tool_results
        .iter()
        .map(|result| tool_call_ids.id_for(&result.call))
        .collect();
    for (tool_result, call_id) in tool_results.iter().zip(&correlation_ids) {
        items.push(json!({
            "type": "function_call",
            "call_id": call_id,
            "name": tool_result.call.name,
            "arguments": tool_result.call.arguments.to_string(),
        }));
    }
    for (tool_result, call_id) in tool_results.into_iter().zip(correlation_ids) {
        items.push(json!({
            "type": "function_call_output",
            "call_id": call_id,
            "output": responses_tool_result_output(&tool_result),
        }));
    }
    items
}

/// Build an OpenAI Responses API request body from `ChatCompletionsData`.
///
/// Transforms the standard harnx `ChatCompletionsData` into the Responses
/// wire shape:
///
/// ```json
/// {
///   "model": "gpt-5.6-sol",
///   "instructions": "System prompt (extracted from first message)",
///   "input": [
///     { "type": "message", "role": "user", "content": [{"type": "input_text", "text": "..."}] },
///     { "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "..."}] },
///     { "type": "function_call", "call_id": "...", "name": "...", "arguments": "..." },
///     { "type": "function_call_output", "call_id": "...", "output": "..." }
///   ],
///   "tools": [
///     { "type": "function", "name": "...", "description": "...", "strict": true, "parameters": {...} }
///   ],
///   "max_output_tokens": 16384,
///   "store": false,
///   "include": ["reasoning.encrypted_content"],
///   "stream": true
/// }
/// ```
///
/// # Wire-shape notes
///
/// - Leading system guidance becomes top-level `instructions` or the first
///   developer input message, according to the caller's compatibility policy.
/// - `input`: array of typed items (`message`, `function_call`, `function_call_output`).
/// - `tools`: flat array, each entry `{type:"function", name, description, strict, parameters}`.
///   Unlike chat/completions, the function fields are NOT nested under a `function` key.
///   `strict` is set per tool; see `responses_function_tool`.
/// - `store`: hard default `false` (server default is `true`).
/// - `include`: always `["reasoning.encrypted_content"]`.
/// - `max_output_tokens`: from `model.max_tokens_param()`, clamped to min 16.
/// - `reasoning`: NOT emitted by this builder; catalog patches own effort and summary.
///   They assign the whole object, e.g.
///   `.body.reasoning = {"effort":"high","summary":"auto"}`, because jaq won't create
///   the missing parent for `.body.reasoning.effort = ...`.
/// - `temperature`/`top_p`: included only if provided; alias patches may `del(.body.temperature)`
///   for reasoning models that reject these params.
/// - `seed`: NOT supported by Responses API; never emitted.
///
/// # Tool-call history round-trip
///
/// When `MessageContent::ToolCalls` is present in history:
/// 1. Reasoning replay consumes `thought`/`thought_signature`.
/// 2. One `function_call` item per tool call (from `tool_results[].call`).
/// 3. One `function_call_output` item per tool result.
///
/// # Extension points
///
/// - Reasoning replay inserts input items BEFORE `function_call` items.
/// - Extract/stream functions handle Responses output format.
pub fn openai_build_responses_body(
    data: ChatCompletionsData,
    model: &Model,
    placement: ResponsesInstructions,
) -> Value {
    let ChatCompletionsData {
        mut messages,
        temperature,
        top_p,
        functions,
        stream,
        attachments_dir: _, // Responses uses same runtime pre-pass as chat
    } = data;

    let messages_len = messages.len();

    // Extract reusable guidance before converting the remaining history.
    let system_message = extract_system_message(&mut messages);
    let instructions = system_message.map(|parts| parts.join("\n\n"));
    let mut tool_call_ids = crate::tool_call_id::ToolCallIdAllocator::new(&messages);

    // Build `input` array from remaining messages
    let mut input: Vec<Value> = messages
        .into_iter()
        .enumerate()
        .flat_map(|(i, message)| {
            let Message { role, content, .. } = message;
            match content {
                MessageContent::ToolCalls(MessageContentToolCalls { tool_results, .. }) => {
                    responses_tool_history_items(tool_results, model, &mut tool_call_ids)
                }
                MessageContent::Text(text) if role.is_assistant() && i != messages_len - 1 => {
                    // Non-final assistant text: strip think tag
                    let stripped = strip_think_tag(&text);
                    vec![json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": stripped.as_ref(),
                        }]
                    })]
                }
                MessageContent::Text(text) if role.is_assistant() => {
                    // Final assistant text: emit as-is (think tag preserved for final)
                    vec![json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": text,
                        }]
                    })]
                }
                MessageContent::Text(text) if role.is_user() => {
                    vec![json!({
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": text,
                        }]
                    })]
                }
                MessageContent::Array(parts) => {
                    // Multimodal: emit input_text and input_image parts
                    #[allow(clippy::unnecessary_filter_map)]
                    let content_parts: Vec<Value> = parts
                        .into_iter()
                        .filter_map(|part| match part {
                            MessageContentPart::Text { text } => Some(json!({
                                "type": "input_text",
                                "text": text,
                            })),
                            MessageContentPart::ImageUrl { image_url } => Some(json!({
                                "type": "input_image",
                                "image_url": image_url.url,
                            })),
                        })
                        .collect();
                    vec![json!({
                        "type": "message",
                        "role": role,
                        "content": content_parts,
                    })]
                }
                _ => {
                    // Fallback: emit as text content
                    vec![json!({
                        "type": "message",
                        "role": role,
                        "content": [{
                            "type": content_type_for_role(&role),
                            "text": content.to_text(),
                        }]
                    })]
                }
            }
        })
        .collect();

    let instructions = instructions::apply(&mut input, instructions, placement);
    let mut body = json!({
        "model": model.real_name(),
        "input": input,
        "store": false,
        "include": ["reasoning.encrypted_content"],
    });

    if let Some(instructions) = instructions {
        body["instructions"] = instructions.into();
    }

    // max_output_tokens: from model.max_tokens_param(), clamped to min 16
    // Responses API rejects max_output_tokens < 16
    if let Some(v) = model.max_tokens_param() {
        let clamped = v.max(16);
        body["max_output_tokens"] = clamped.into();
    }

    // temperature/top_p: include only if provided
    // Note: alias patches may `del(.body.temperature)` for reasoning models
    // that reject temperature/top_p. We emit them if provided and let patches
    // remove them as needed.
    if let Some(v) = temperature {
        body["temperature"] = v.into();
    }
    if let Some(v) = top_p {
        body["top_p"] = v.into();
    }

    // stream flag
    if stream {
        body["stream"] = true.into();
    }

    if let Some(functions) = functions {
        body["tools"] = functions.into_iter().map(responses_function_tool).collect();
    }

    body
}

/// Build one Responses `tools` entry. Responses flattens the function
/// fields into the entry, `{type, name, description, strict, parameters}`,
/// rather than nesting them under a `function` key as chat/completions does.
///
/// A tool is sent in strict mode whenever its schema can be converted, so
/// the model's arguments always match it. Leaving `strict` out instead lets
/// Responses do its own conversion, which loses which properties were
/// optional and has GPT models fill them with `""` or `0` placeholders.
fn responses_function_tool(func: harnx_core::tool::ToolDeclaration) -> Value {
    let (strict, parameters) = match crate::openai_strict::strict_parameters(&func.parameters) {
        Ok(parameters) => (true, parameters),
        Err(reason) => {
            debug!("sending tool '{}' without strict mode: {reason}", func.name);
            (false, func.parameters.into_value())
        }
    };
    json!({
        "type": "function",
        "name": func.name,
        "description": func.description,
        "strict": strict,
        "parameters": parameters,
    })
}

/// Return the content type for a given role.
///
/// Responses API uses `input_text` for user messages and `output_text` for
/// assistant messages. System messages are extracted to `instructions` top-level.
fn content_type_for_role(role: &MessageRole) -> &'static str {
    match role {
        MessageRole::User => "input_text",
        MessageRole::Assistant => "output_text",
        MessageRole::System => "input_text", // Shouldn't happen (extracted)
        MessageRole::Tool => "input_text",   // Tool role shouldn't appear directly
    }
}

/// Convert a tool result's output to a string for `function_call_output`.
///
/// Mirrors `openai_tool_message_content` from openai.rs but returns the
/// string directly (not wrapped for chat/completions wire shape).
fn responses_tool_result_output(tool_result: &ToolResult) -> String {
    // Use the same logic as openai.rs: stringify the output Value.
    // For complex outputs, the JSON string representation is used.
    tool_result.output.to_string()
}

/// Normalizes Responses API usage to the OTel-subset convention.
///
/// The OpenAI Responses API (`/v1/responses`) is an OpenAI-family endpoint and uses
/// `normalize_cache_usage` with the per-model `cache_accounting` flag. This handles
/// proxies like LiteLLM/agentgateway that may front a disjoint backend (Anthropic/Bedrock)
/// while exposing an OpenAI-compatible wire format. The default `subset` is correct
/// for direct OpenAI and well-behaved proxies that normalize themselves.
fn openai_normalize_responses_usage(
    usage: &Value,
    accounting: CacheAccounting,
    model_name: &str,
) -> StreamingUsage {
    let details = &usage["input_tokens_details"];
    let reported = StreamingUsage {
        input_tokens: usage["input_tokens"].as_u64(),
        output_tokens: usage["output_tokens"].as_u64(),
        cached_tokens: details["cached_tokens"]
            .as_u64()
            .or_else(|| usage["cache_read_input_tokens"].as_u64()),
        cache_write_tokens: details["cache_write_tokens"]
            .as_u64()
            .or_else(|| details["cache_creation_tokens"].as_u64())
            .or_else(|| usage["cache_creation_input_tokens"].as_u64()),
    };
    crate::openai::normalize_reported_usage(reported, accounting, model_name)
}

/// Parse a Responses tool-call arguments string into a JSON value.
///
/// An empty string maps to an empty object `{}` (the API omits arguments for
/// no-arg calls). A non-empty but malformed string is a hard error, matching the
/// chat parser (`openai.rs`) rather than silently degrading to `{}`.
fn parse_responses_tool_arguments(name: &str, arguments: &str) -> Result<Value> {
    if arguments.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(arguments)
        .with_context(|| format!("Tool call '{name}' have non-JSON arguments '{arguments}'"))
}

fn openai_reasoning_provenance(model_name: &str) -> harnx_core::tool::ReasoningProvenance {
    harnx_core::tool::ReasoningProvenance {
        protocol: harnx_core::tool::ReasoningProtocol::OpenAiEncryptedReasoning,
        model: Some(model_name.to_string()),
    }
}

fn extract_responses_tool_call(
    item: &Value,
    encrypted_content: Option<&str>,
    model: &Model,
) -> Result<ToolCall> {
    let name = item["name"].as_str().unwrap_or_default();
    let arguments =
        parse_responses_tool_arguments(name, item["arguments"].as_str().unwrap_or_default())?;
    let provenance = encrypted_content.map(|_| openai_reasoning_provenance(model.real_name()));
    Ok(ToolCall::new(
        name.to_string(),
        arguments,
        item["call_id"].as_str().map(str::to_string),
        encrypted_content.map(str::to_string),
    )
    .with_provenance(provenance))
}

/// Parse a non-streaming OpenAI Responses API JSON into `ChatCompletionsOutput`.
///
/// Mirrors `gemini_extract_chat_completions_text` but reads the Responses `output[]` array.
/// The Responses API output shape differs from chat/completions:
///
/// ```json
/// {
///   "id": "resp_abc123",
///   "output": [
///     { "type": "reasoning", "summary": [{ "type": "summary_text", "text": "..." }], "encrypted_content": "..." },
///     { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "..." }] },
///     { "type": "function_call", "call_id": "...", "name": "...", "arguments": "{...}" }
///   ],
///   "usage": {
///     "input_tokens": 100,
///     "output_tokens": 50,
///     "input_tokens_details": { "cached_tokens": 20 }
///   }
/// }
/// ```
///
/// # Output item types
///
/// - `message`: Extract `output_text` parts into `text`.
/// - `reasoning`: Extract summary text into `thought`; capture `encrypted_content` for replay.
///   When a `function_call` follows, the encrypted content becomes the tool call's
///   `thought_signature` (mirrors Gemini `thoughtSignature` handling).
/// - `function_call`: Parse arguments JSON, capture `call_id`, and associate prior reasoning's
///   `encrypted_content` as `thought_signature`.
///
/// # Usage field names
///
/// Responses API uses `input_tokens` / `output_tokens` (not `prompt_tokens` / `completion_tokens`).
/// Cache reads are under `usage.input_tokens_details.cached_tokens`; cache writes use
/// `cache_write_tokens` or proxy alias `cache_creation_tokens`.
///
/// # Wire-shape note
///
/// The `encrypted_content` field on reasoning items contains an opaque blob for reasoning replay.
/// This is captured into `thought_signature` on the tool call to enable stateless replay across
/// tool turns.
pub fn openai_extract_responses(data: &Value, model: &Model) -> Result<ChatCompletionsOutput> {
    let mut text_parts = vec![];
    let mut thought_parts = vec![];
    let mut tool_calls = vec![];
    // Track the most recent encrypted_content for associating with function_call
    // (Responses may interleave reasoning + function_call items)
    let mut pending_encrypted_content: Option<String> = None;

    if let Some(output_items) = data["output"].as_array() {
        for item in output_items {
            let item_type = item["type"].as_str().unwrap_or("");

            match item_type {
                "message" => {
                    // Extract output_text content parts
                    if let Some(content_parts) = item["content"].as_array() {
                        for content_part in content_parts {
                            if content_part["type"].as_str() == Some("output_text") {
                                if let Some(text) = content_part["text"].as_str() {
                                    text_parts.push(text);
                                }
                            }
                        }
                    }
                }
                "reasoning" => {
                    // Extract summary text into thought
                    // The summary is an array of summary_text parts
                    if let Some(summary_parts) = item["summary"].as_array() {
                        for summary_part in summary_parts {
                            if summary_part["type"].as_str() == Some("summary_text") {
                                if let Some(text) = summary_part["text"].as_str() {
                                    thought_parts.push(text);
                                }
                            }
                        }
                    }
                    // Capture encrypted_content for tool call thought_signature
                    // Wire-shape note: field name is `encrypted_content` per Responses API spec.
                    if let Some(encrypted) = item["encrypted_content"].as_str() {
                        pending_encrypted_content = Some(encrypted.to_string());
                    }
                }
                "function_call" => tool_calls.push(extract_responses_tool_call(
                    item,
                    pending_encrypted_content.as_deref(),
                    model,
                )?),
                _ => {
                    // Ignore unknown item types (e.g., function_call_output in response)
                    trace!("Unknown output item type: {}", item_type);
                }
            }
        }
    }

    // Join text and thought parts
    let text = text_parts.join("\n\n");
    let thought = if thought_parts.is_empty() {
        None
    } else {
        Some(thought_parts.join("\n\n"))
    };

    // Validate we got something
    if text.is_empty() && tool_calls.is_empty() && thought.is_none() {
        bail!("Invalid Responses output: no text, tool_calls, or reasoning found in: {data}");
    }

    let usage =
        openai_normalize_responses_usage(&data["usage"], model.cache_accounting(), model.name());

    // Extract response id
    let id = data["id"].as_str().map(|s| s.to_string());

    Ok(ChatCompletionsOutput {
        text,
        tool_calls,
        thought,
        id,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cached_tokens: usage.cached_tokens,
        cache_write_tokens: usage.cache_write_tokens,
    })
}

// ================================================================
// Streaming Support (t6)
// ================================================================

use std::collections::HashMap;

use reqwest::RequestBuilder;

/// Mutable accumulator state for the Responses streaming parser.
///
/// Unlike chat/completions where tool calls arrive in delta chunks, Responses
/// sends discrete events: `output_item.added`, `function_call_arguments.delta`,
/// and `function_call_arguments.done`. This struct tracks in-progress tool calls
/// and reasoning state across events.
#[derive(Default)]
pub struct ResponsesStreamState {
    cache_accounting: CacheAccounting,
    model_name: String,
    model_real_name: String,
    /// Pending function calls indexed by item_id: (name, args_buffer, call_id)
    /// When `function_call_arguments.done` arrives, we finalize and emit.
    pub pending_tool_calls: HashMap<String, PendingToolCall>,
    /// Most recent reasoning item's encrypted_content for attaching to tool calls
    pub encrypted_content: Option<String>,
    /// Current reasoning item_id (to track which encrypted_content belongs to which item)
    pub reasoning_item_id: Option<String>,
}

/// A pending tool call being accumulated across streaming events.
#[derive(Default)]
pub struct PendingToolCall {
    pub name: String,
    pub arguments: String,
    pub call_id: Option<String>,
}

impl ResponsesStreamState {
    fn for_model(model: &Model) -> Self {
        Self {
            cache_accounting: model.cache_accounting(),
            model_name: model.name().to_string(),
            model_real_name: model.real_name().to_string(),
            ..Default::default()
        }
    }

    fn model_real_name(&self) -> &str {
        &self.model_real_name
    }
}

fn responses_output_item_added(state: &mut ResponsesStreamState, data: &Value) {
    let item = &data["item"];
    let item_id = item["id"].as_str().unwrap_or_default();
    match item["type"].as_str() {
        Some("function_call") => {
            state.pending_tool_calls.insert(
                item_id.to_string(),
                PendingToolCall {
                    name: item["name"].as_str().unwrap_or_default().to_string(),
                    arguments: String::new(),
                    call_id: item["call_id"].as_str().map(str::to_string),
                },
            );
        }
        Some("reasoning") => {
            state.reasoning_item_id = Some(item_id.to_string());
            state.encrypted_content = None;
        }
        _ => {}
    }
}

fn responses_function_arguments_delta(state: &mut ResponsesStreamState, data: &Value) {
    let item_id = data["item_id"].as_str().unwrap_or_default();
    if let Some(pending) = state.pending_tool_calls.get_mut(item_id) {
        if let Some(delta) = data["delta"].as_str() {
            pending.arguments.push_str(delta);
        }
    }
}

/// The event that finishes a call (`function_call_arguments.done` or
/// `output_item.done`) carries the complete arguments string, so it replaces
/// whatever the deltas assembled. The deltas stand in only when a provider
/// leaves that string out or sends it empty.
fn responses_adopt_final_arguments(
    state: &mut ResponsesStreamState,
    item_id: &str,
    arguments: Option<&str>,
) {
    let Some(arguments) = arguments.filter(|arguments| !arguments.is_empty()) else {
        return;
    };
    let Some(pending) = state.pending_tool_calls.get_mut(item_id) else {
        return;
    };
    if pending.arguments == arguments {
        return;
    }
    if !pending.arguments.is_empty() {
        warn!(
            "Tool call '{}': streamed arguments differ from the final arguments string; using the final string",
            pending.name
        );
    }
    pending.arguments = arguments.to_string();
}

fn responses_function_arguments_done(
    state: &mut ResponsesStreamState,
    handler: &mut SseHandler,
    data: &Value,
) -> Result<()> {
    let item_id = data["item_id"].as_str().unwrap_or_default();
    responses_adopt_final_arguments(state, item_id, data["arguments"].as_str());
    responses_finalize_tool_call(state, handler, item_id)
}

fn responses_finalize_tool_call(
    state: &mut ResponsesStreamState,
    handler: &mut SseHandler,
    item_id: &str,
) -> Result<()> {
    let Some(pending) = state.pending_tool_calls.remove(item_id) else {
        return Ok(());
    };
    let arguments = parse_responses_tool_arguments(&pending.name, &pending.arguments)?;
    // Tag provenance for OpenAI encrypted_content (issue #1804)
    let thought_signature = state.encrypted_content.clone();
    let provenance = thought_signature
        .as_ref()
        .map(|_| openai_reasoning_provenance(state.model_real_name()));
    handler.tool_call(
        ToolCall::new(pending.name, arguments, pending.call_id, thought_signature)
            .with_provenance(provenance),
    )
}

fn responses_output_item_done(
    state: &mut ResponsesStreamState,
    handler: &mut SseHandler,
    data: &Value,
) -> Result<()> {
    let item = &data["item"];
    match item["type"].as_str() {
        Some("reasoning") => {
            if let Some(encrypted) = item["encrypted_content"].as_str() {
                state.encrypted_content = Some(encrypted.to_string());
            }
            Ok(())
        }
        Some("function_call") => {
            let item_id = item["id"].as_str().unwrap_or_default();
            responses_adopt_final_arguments(state, item_id, item["arguments"].as_str());
            responses_finalize_tool_call(state, handler, item_id)
        }
        _ => Ok(()),
    }
}

fn responses_completed(state: &mut ResponsesStreamState, handler: &mut SseHandler, data: &Value) {
    if let Some(encrypted) = &state.encrypted_content {
        let provenance = openai_reasoning_provenance(state.model_real_name());
        handler.attach_thought_signature_to_pending_tool_calls(encrypted.clone(), provenance);
    }
    state.encrypted_content = None;

    let Some(usage) = data["response"]
        .get("usage")
        .filter(|value| value.is_object())
    else {
        return;
    };
    handler.set_usage(openai_normalize_responses_usage(
        usage,
        state.cache_accounting,
        &state.model_name,
    ));
}

pub(crate) fn responses_stream_error(data: &Value) -> Result<()> {
    if let Some(err_obj) = data.get("error").or_else(|| {
        data.get("response")
            .and_then(|response| response.get("error"))
    }) {
        return crate::catch_stream_error(&json!({"error": err_obj}));
    }
    crate::catch_stream_error(data)
}

/// Process a single Responses SSE event.
///
/// This is extracted for unit testing without a live server. The async wrapper
/// `openai_responses_streaming` calls this for each message.
///
/// # Event types handled
///
/// - `response.output_text.delta`: Text deltas → `handler.text`
/// - `response.reasoning_summary_text.delta` / `response.reasoning_text.delta`: Reasoning → `handler.thought`
/// - `response.output_item.added`: Record new item (function_call or reasoning)
/// - `response.function_call_arguments.delta`: Accumulate args for pending tool call
/// - `response.function_call_arguments.done` / `response.output_item.done`: Finalize tool call
///   with the event's complete `arguments` string
/// - `response.completed`: Usage stats → `handler.set_usage`
/// - Error events → `catch_error`
///
/// # Wire-shape notes
///
/// - Usage is nested under `data["response"]["usage"]` on `response.completed`
/// - Reasoning `encrypted_content` is on the item under `data["encrypted_content"]`
/// - Function call `arguments` arrives as JSON string deltas, and again in full on
///   `arguments.done` and `output_item.done`; the full string wins when present
pub(crate) fn openai_handle_responses_event(
    state: &mut ResponsesStreamState,
    handler: &mut SseHandler,
    event_type: &str,
    data: &Value,
) -> Result<()> {
    match event_type {
        // Text output deltas
        "response.output_text.delta" => {
            if let Some(delta) = data["delta"].as_str() {
                handler.text(delta)?;
            }
        }

        // Reasoning summary deltas (primary source)
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            if let Some(delta) = data["delta"].as_str() {
                handler.thought(delta)?;
            }
        }

        // New output item added: track in state
        "response.output_item.added" => responses_output_item_added(state, data),

        // Accumulate function call arguments
        "response.function_call_arguments.delta" => {
            responses_function_arguments_delta(state, data);
        }

        // Function call arguments done: finalize and emit
        "response.function_call_arguments.done" => {
            responses_function_arguments_done(state, handler, data)?;
        }

        // Output item done: capture reasoning encrypted_content, finalize function_call
        "response.output_item.done" => responses_output_item_done(state, handler, data)?,

        // Response completed: emit usage and attach late reasoning if needed
        "response.completed" => responses_completed(state, handler, data),

        // Error handling
        "response.failed" | "response.error" | "error" => return responses_stream_error(data),

        // Ignore other events
        _ => {
            trace!("Unhandled Responses SSE event: {}", event_type);
        }
    }

    Ok(())
}

/// Process a streaming Responses SSE event (wrapper for testing).
///
/// Parses `message.data` as JSON and delegates to `openai_handle_responses_event`.
fn handle_responses_sse_message(
    state: &mut ResponsesStreamState,
    handler: &mut SseHandler,
    message: &crate::SseMmessage,
) -> Result<bool> {
    if handler.aborted() {
        return Ok(true);
    }

    // Parse JSON data
    let data: Value = match serde_json::from_str(&message.data) {
        Ok(d) => d,
        Err(e) => {
            // If data is not valid JSON, log and continue
            trace!("Failed to parse SSE data as JSON: {}", e);
            return Ok(false);
        }
    };

    debug!("Responses SSE event: {} data={}", message.event, data);
    harnx_core::llm_trace::stream_event("openai_responses", &data);

    // Dispatch based on event type (message.event) or data["type"]
    let event_type = message.event.as_str();

    // Also check data["type"] as some events may use that instead
    let effective_event_type = if event_type.is_empty() || event_type == "message" {
        data["type"].as_str().unwrap_or("")
    } else {
        event_type
    };

    openai_handle_responses_event(state, handler, effective_event_type, &data)?;

    Ok(effective_event_type == "response.completed")
}

/// Stream OpenAI Responses API output.
///
/// Uses `sse_stream` to process typed SSE events. The Responses API sends
/// discrete event types (`response.output_text.delta`, `response.function_call_arguments.delta`,
/// etc.) rather than monolithic data chunks like chat/completions.
pub async fn openai_responses_streaming(
    builder: RequestBuilder,
    handler: &mut SseHandler,
    model: &Model,
) -> Result<()> {
    responses_streaming_with_content_type(builder, handler, model, SseContentType::Required).await
}

pub(crate) async fn responses_streaming_with_content_type(
    builder: RequestBuilder,
    handler: &mut SseHandler,
    model: &Model,
    content_type: SseContentType,
) -> Result<()> {
    let mut state = ResponsesStreamState::for_model(model);
    let mut finished = false;

    let handle = |message: crate::SseMmessage| -> Result<bool> {
        finished = handle_responses_sse_message(&mut state, handler, &message)?;
        Ok(finished)
    };

    crate::sse_stream_with_content_type(builder, handle, content_type).await?;
    if content_type == SseContentType::Required {
        return Ok(());
    }
    anyhow::ensure!(
        finished || handler.aborted(),
        "Codex response stream ended before response.completed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::message::{
        Message, MessageContent, MessageContentPart, MessageContentToolCalls, MessageRole,
    };
    use harnx_core::model::Model;
    use harnx_core::tool::{ToolCall, ToolResult};

    /// Helper to create a simple model for tests.
    fn test_model() -> Model {
        Model::new("openai", "gpt-5.6-sol")
    }

    struct TestReasoning<'a> {
        id: Option<&'a str>,
        signature: &'a str,
        protocol: harnx_core::tool::ReasoningProtocol,
        model: &'a str,
    }

    fn reasoning_call(name: &str, arguments: Value, reasoning: TestReasoning<'_>) -> ToolCall {
        ToolCall::new(
            name.to_string(),
            arguments,
            reasoning.id.map(str::to_string),
            Some(reasoning.signature.to_string()),
        )
        .with_provenance(Some(harnx_core::tool::ReasoningProvenance {
            protocol: reasoning.protocol,
            model: Some(reasoning.model.to_string()),
        }))
    }

    fn openai_reasoning_call(
        name: &str,
        arguments: Value,
        id: Option<&str>,
        signature: &str,
    ) -> ToolCall {
        reasoning_call(
            name,
            arguments,
            TestReasoning {
                id,
                signature,
                protocol: harnx_core::tool::ReasoningProtocol::OpenAiEncryptedReasoning,
                model: "gpt-5.6-sol",
            },
        )
    }

    /// Helper to create a model with max_tokens_param.
    fn test_model_with_max_tokens(tokens: isize) -> Model {
        let mut model = Model::new("openai", "gpt-5.6-sol");
        model.set_max_tokens(Some(tokens), true);
        model
    }

    fn assert_output_usage(actual: &ChatCompletionsOutput, expected: &CompletionTokenUsage) {
        assert_eq!(
            (
                actual.input_tokens,
                actual.output_tokens,
                actual.cached_tokens,
                actual.cache_write_tokens,
            ),
            (
                Some(expected.input_tokens),
                Some(expected.output_tokens),
                Some(expected.cached_tokens),
                Some(expected.cache_write_tokens),
            )
        );
        assert!(expected.input_tokens >= expected.cached_tokens + expected.cache_write_tokens);
    }

    fn assert_usage(actual: &CompletionTokenUsage, expected: &CompletionTokenUsage) {
        assert_eq!(actual, expected);
        assert!(actual.input_tokens >= actual.cached_tokens + actual.cache_write_tokens);
    }

    #[test]
    fn test_system_message_extracted_to_instructions() {
        let data = ChatCompletionsData {
            messages: vec![
                Message::new(
                    MessageRole::System,
                    MessageContent::Text("You are helpful.".into()),
                ),
                Message::new(MessageRole::User, MessageContent::Text("Hello".into())),
            ],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        assert_eq!(body["instructions"], "You are helpful.");
        assert!(
            body.get("messages").is_none(),
            "Should not have messages key"
        );
        let input = body["input"].as_array().expect(".Should have input array");
        assert_eq!(input.len(), 1, "Should have only user message in input");
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[0]["role"], "user");
    }

    #[test]
    fn test_system_message_parts_joined_with_newlines() {
        let data = ChatCompletionsData {
            messages: vec![
                Message::new(
                    MessageRole::System,
                    MessageContent::Array(vec![
                        MessageContentPart::Text {
                            text: "Part one.".into(),
                        },
                        MessageContentPart::Text {
                            text: "Part two.".into(),
                        },
                    ]),
                ),
                Message::new(MessageRole::User, MessageContent::Text("Hi".into())),
            ],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        assert_eq!(body["instructions"], "Part one.\n\nPart two.");
    }

    #[test]
    fn convertible_tool_schemas_are_sent_in_strict_mode() {
        let declaration = |name: &str, parameters: Value| harnx_core::tool::ToolDeclaration {
            coalesce: None,
            prompt: None,
            name: name.into(),
            description: String::new(),
            parameters: harnx_core::tool::JsonSchema::new(parameters),
            mcp_tool_name: None,
            mcp_server_name: None,
            call_template: None,
            result_template: None,
            idempotent_hint: None,
            read_only_hint: None,
            kind: None,
        };
        let tools = [
            responses_function_tool(declaration(
                "add_plan",
                json!({
                    "type": "object",
                    "properties": {"name": {"type": "string"}, "content": {"type": "string"}},
                    "required": ["name"]
                }),
            )),
            responses_function_tool(declaration(
                "set_env",
                json!({
                    "type": "object",
                    "properties": {
                        "env": {"type": "object", "additionalProperties": {"type": "string"}}
                    }
                }),
            )),
        ];
        let summary =
            |tool: &Value| json!({"strict": tool["strict"], "parameters": tool["parameters"]});
        assert_eq!(
            summary(&tools[0]),
            json!({
                "strict": true,
                "parameters": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "content": {"type": ["string", "null"]}
                    },
                    "required": ["name", "content"],
                    "additionalProperties": false
                }
            })
        );
        // A free-form map has no strict form, so the schema goes as declared.
        assert_eq!(
            summary(&tools[1]),
            json!({
                "strict": false,
                "parameters": {
                    "type": "object",
                    "properties": {
                        "env": {"type": "object", "additionalProperties": {"type": "string"}}
                    }
                }
            })
        );
    }

    #[test]
    fn test_tools_flat_array() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: Some(vec![harnx_core::tool::ToolDeclaration {
                coalesce: None,
                prompt: None,
                name: "get_weather".into(),
                description: "Get weather".into(),
                parameters: harnx_core::tool::JsonSchema::default(),
                mcp_tool_name: None,
                mcp_server_name: None,
                call_template: None,
                result_template: None,
                idempotent_hint: None,
                read_only_hint: None,
                kind: None,
            }]),
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        let tools = body["tools"].as_array().expect("Should have tools array");
        assert_eq!(tools.len(), 1);
        // Verify flat structure (not nested under `function`)
        let tool = &tools[0];
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["name"], "get_weather");
        assert_eq!(tool["description"], "Get weather");
        // An empty schema has no strict form.
        assert_eq!(tool["strict"], false);
        assert!(
            tool.get("function").is_none(),
            "Tool should NOT have nested 'function' key"
        );
    }

    #[test]
    fn test_store_false_and_include_always_present() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        assert_eq!(body["store"], false);
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    }

    #[test]
    fn test_no_messages_key_no_seed() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        assert!(
            body.get("messages").is_none(),
            "Should not have 'messages' key"
        );
        assert!(body.get("seed").is_none(), "Should not have 'seed' key");
    }

    #[test]
    fn test_tool_call_history_round_trips() {
        let tool_call = ToolCall::new(
            "get_weather".into(),
            serde_json::json!({"location": "SF"}),
            Some("call_123".into()),
            None,
        );
        let tool_result = ToolResult::new(tool_call, serde_json::json!({"temp": 72}));

        let data = ChatCompletionsData {
            messages: vec![
                Message::new(
                    MessageRole::User,
                    MessageContent::Text("What's the weather?".into()),
                ),
                Message::new(
                    MessageRole::Assistant,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        vec![tool_result],
                        "".into(),
                        None,
                    )),
                ),
            ],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        let input = body["input"].as_array().expect("Should have input array");
        assert!(
            input.len() >= 3,
            "Should have user message + function_call + function_call_output"
        );

        // Find the function_call item
        let fc = input
            .iter()
            .find(|item| item["type"] == "function_call")
            .expect("Should have function_call item");
        assert_eq!(fc["call_id"], "call_123");
        assert_eq!(fc["name"], "get_weather");
        assert_eq!(fc["arguments"], r#"{"location":"SF"}"#);

        // Find the function_call_output item
        let fco = input
            .iter()
            .find(|item| item["type"] == "function_call_output")
            .expect("Should have function_call_output item");
        assert_eq!(fco["call_id"], "call_123");
        assert_eq!(fco["output"], r#"{"temp":72}"#);
    }

    #[test]
    fn test_max_output_tokens_clamped_to_min_16() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        // Model with max_tokens below min
        let model = test_model_with_max_tokens(10);
        let body = openai_build_responses_body(data, &model, ResponsesInstructions::TopLevel);

        assert_eq!(body["max_output_tokens"], 16, "Should clamp to min 16");
    }

    #[test]
    fn test_stream_flag() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: true,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        assert_eq!(body["stream"], true);
    }

    #[test]
    fn test_temperature_and_top_p_included_if_provided() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: Some(0.7),
            top_p: Some(0.9),
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        assert_eq!(body["temperature"], 0.7);
        assert_eq!(body["top_p"], 0.9);
    }

    #[test]
    fn test_temperature_top_p_omitted_if_none() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        assert!(body.get("temperature").is_none());
        assert!(body.get("top_p").is_none());
    }

    #[test]
    fn test_multimodal_input_image() {
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Array(vec![
                    MessageContentPart::Text {
                        text: "What's in this image?".into(),
                    },
                    MessageContentPart::ImageUrl {
                        image_url: harnx_core::message::ImageUrl {
                            url: "https://example.com/image.png".into(),
                        },
                    },
                ]),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        let input = body["input"].as_array().expect("Should have input array");
        assert_eq!(input.len(), 1);
        let msg = &input[0];
        assert_eq!(msg["type"], "message");
        assert_eq!(msg["role"], "user");
        let content = msg["content"]
            .as_array()
            .expect("Should have content array");
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[0]["text"], "What's in this image?");
        assert_eq!(content[1]["type"], "input_image");
        assert_eq!(content[1]["image_url"], "https://example.com/image.png");
    }

    #[test]
    fn test_assistant_strips_think_tag_for_non_final() {
        let data = ChatCompletionsData {
            messages: vec![
                Message::new(MessageRole::User, MessageContent::Text("Hi".into())),
                Message::new(
                    MessageRole::Assistant,
                    MessageContent::Text(
                        "<think>some reasoning</think>\n\nHere's my answer.".into(),
                    ),
                ),
                Message::new(MessageRole::User, MessageContent::Text("Thanks".into())),
            ],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        let input = body["input"].as_array().expect("Should have input array");
        assert_eq!(input.len(), 3);
        let assistant_msg = &input[1];
        assert_eq!(assistant_msg["type"], "message");
        assert_eq!(assistant_msg["role"], "assistant");
        let content = assistant_msg["content"]
            .as_array()
            .expect("Should have content array");
        assert_eq!(content[0]["type"], "output_text");
        assert_eq!(content[0]["text"], "Here's my answer.");
    }

    #[test]
    fn test_model_name_from_real_name() {
        let model = Model::new("openai", "custom-model-name");
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body = openai_build_responses_body(data, &model, ResponsesInstructions::TopLevel);

        assert_eq!(body["model"], "custom-model-name");
    }

    // ================================================================
    // Tests for openai_extract_responses
    // ================================================================

    #[test]
    fn test_extract_text_only_response() {
        let responses_json = json!({
            "id": "resp_test123",
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        { "type": "output_text", "text": "Hello, how can I help?" }
                    ]
                }
            ],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 20,
                "input_tokens_details": {
                    "cached_tokens": 5,
                    "cache_write_tokens": 2
                }
            }
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        assert_eq!(
            (
                output.text.as_str(),
                output.tool_calls.len(),
                output.thought.as_deref(),
                output.id.as_deref(),
            ),
            ("Hello, how can I help?", 0, None, Some("resp_test123"))
        );
        assert_output_usage(
            &output,
            &CompletionTokenUsage {
                input_tokens: 10,
                output_tokens: 20,
                cached_tokens: 5,
                cache_write_tokens: 2,
            },
        );
    }

    #[test]
    fn responses_disjoint_accounting_adds_cache_buckets_on_both_paths() {
        let mut model = test_model();
        model.data_mut().cache_accounting = Some(CacheAccounting::Disjoint);
        let usage = json!({
            "input_tokens": 60,
            "output_tokens": 5,
            "input_tokens_details": {
                "cached_tokens": 20,
                "cache_creation_tokens": 10
            }
        });
        let response = json!({
            "id": "resp_disjoint",
            "output": [{
                "type": "message",
                "content": [{"type": "output_text", "text": "Hello"}]
            }],
            "usage": usage.clone()
        });
        let output = openai_extract_responses(&response, &model)
            .expect("disjoint Responses usage should parse");
        let expected = CompletionTokenUsage {
            input_tokens: 90,
            output_tokens: 5,
            cached_tokens: 20,
            cache_write_tokens: 10,
        };
        assert_output_usage(&output, &expected);

        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::for_model(&model);
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.completed",
            &json!({"response": {"usage": usage}}),
        )
        .expect("disjoint streaming usage should parse");
        let (_, _, _, usage) = handler.take();
        assert_usage(&usage, &expected);
    }

    #[test]
    fn responses_keep_unreported_counts_absent_on_both_paths() {
        let model = test_model();
        let cases = [
            (json!({"input_tokens": 100}), (Some(100), None, None, None)),
            (
                json!({"output_tokens": 5, "input_tokens_details": {"cached_tokens": 0}}),
                (None, Some(5), Some(0), None),
            ),
            (Value::Null, (None, None, None, None)),
        ];

        for (usage, expected) in cases {
            let response = json!({
                "id": "resp_partial",
                "output": [{
                    "type": "message",
                    "content": [{"type": "output_text", "text": "Hello"}]
                }],
                "usage": usage.clone()
            });
            let output =
                openai_extract_responses(&response, &model).expect("partial usage should parse");
            assert_eq!(
                (
                    output.input_tokens,
                    output.output_tokens,
                    output.cached_tokens,
                    output.cache_write_tokens,
                ),
                expected,
                "non-streaming {usage}"
            );

            let (mut handler, _rx) = test_handler();
            let mut state = ResponsesStreamState::for_model(&model);
            openai_handle_responses_event(
                &mut state,
                &mut handler,
                "response.completed",
                &json!({"response": response}),
            )
            .expect("partial streaming usage should parse");
            let reported = handler.usage();
            assert_eq!(
                (
                    reported.input_tokens,
                    reported.output_tokens,
                    reported.cached_tokens,
                    reported.cache_write_tokens,
                ),
                expected,
                "streaming {usage}"
            );
        }
    }

    #[test]
    fn test_extract_tool_call_response() {
        let responses_json = json!({
            "id": "resp_tool123",
            "output": [
                {
                    "type": "function_call",
                    "call_id": "call_abc",
                    "name": "get_weather",
                    "arguments": "{\"location\": \"SF\"}"
                }
            ],
            "usage": {
                "input_tokens": 15,
                "output_tokens": 10
            }
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        assert!(output.text.is_empty());
        assert_eq!(output.tool_calls.len(), 1);
        let call = &output.tool_calls[0];
        assert_eq!(call.name, "get_weather");
        assert_eq!(call.id, Some("call_abc".to_string()));
        assert_eq!(call.arguments, json!({"location": "SF"}));
        assert!(call.thought_signature.is_none());
    }

    #[test]
    fn test_extract_tool_call_malformed_arguments_errors() {
        // Non-empty but malformed arguments must surface an error instead of
        // silently degrading to `{}` (matches the chat parser).
        let responses_json = json!({
            "id": "resp_tool_bad",
            "output": [
                {
                    "type": "function_call",
                    "call_id": "call_bad",
                    "name": "get_weather",
                    "arguments": "{\"location\": "
                }
            ],
            "usage": {
                "input_tokens": 15,
                "output_tokens": 10
            }
        });

        let err = openai_extract_responses(&responses_json, &test_model())
            .expect_err("Malformed arguments should surface an error");

        let msg = err.to_string();
        assert!(
            msg.contains("non-JSON arguments"),
            "unexpected error message: {msg}"
        );
        assert!(
            msg.contains("get_weather"),
            "error should name the tool call: {msg}"
        );
    }

    #[test]
    fn test_parse_responses_tool_arguments_empty_defaults_to_object() {
        // Empty -> `{}` (API omits arguments for no-arg calls).
        let parsed = parse_responses_tool_arguments("noop", "").expect("empty is ok");
        assert_eq!(parsed, json!({}));
    }

    #[test]
    fn test_parse_responses_tool_arguments_valid_object_round_trips() {
        let parsed = parse_responses_tool_arguments("get_weather", r#"{"city":"NYC"}"#)
            .expect("valid object is ok");
        assert_eq!(parsed, json!({"city": "NYC"}));
    }

    #[test]
    fn test_parse_responses_tool_arguments_malformed_errors_with_context() {
        // Malformed / truncated -> error naming the tool and echoing the raw args.
        let err = parse_responses_tool_arguments("get_weather", r#"{"city":"#)
            .expect_err("truncated object should error");
        let msg = err.to_string();
        assert!(msg.contains("non-JSON arguments"), "message: {msg}");
        assert!(msg.contains("get_weather"), "should name the tool: {msg}");
    }

    #[test]
    fn test_parse_responses_tool_arguments_whitespace_only_errors() {
        // Whitespace-only is not valid JSON -> error (distinct from the empty case).
        let result = parse_responses_tool_arguments("noop", "   ");
        assert!(
            result.is_err(),
            "whitespace-only args should error, not default to {{}}"
        );
    }

    #[test]
    fn test_parse_responses_tool_arguments_bare_literal_passes_through() {
        // Bare JSON literals are valid JSON and pass through unchanged, matching the
        // chat parser (`openai.rs`), which likewise does not enforce object-shaped args.
        let parsed =
            parse_responses_tool_arguments("noop", "123").expect("number literal is valid JSON");
        assert_eq!(parsed, json!(123));
    }

    #[test]
    fn test_extract_reasoning_and_tool_call() {
        // Reasoning followed by tool call: encrypted_content -> thought_signature
        let responses_json = json!({
            "id": "resp_reasoning_tool",
            "output": [
                {
                    "type": "reasoning",
                    "summary": [
                        { "type": "summary_text", "text": "Thinking about weather..." }
                    ],
                    "encrypted_content": "ENCRYPTED_BLOB_123"
                },
                {
                    "type": "function_call",
                    "call_id": "call_xyz",
                    "name": "get_weather",
                    "arguments": "{\"city\": \"NYC\"}"
                }
            ],
            "usage": {
                "input_tokens": 100,
                "output_tokens": 200
            }
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        // Thought contains reasoning summary
        assert_eq!(
            output.thought,
            Some("Thinking about weather...".to_string())
        );
        // Tool call gets encrypted_content as thought_signature
        assert_eq!(output.tool_calls.len(), 1);
        let call = &output.tool_calls[0];
        assert_eq!(call.name, "get_weather");
        assert_eq!(
            call.thought_signature,
            Some("ENCRYPTED_BLOB_123".to_string())
        );
    }

    #[test]
    fn test_extract_multiple_text_parts() {
        let responses_json = json!({
            "id": "resp_multi",
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        { "type": "output_text", "text": "Part one." },
                        { "type": "output_text", "text": "Part two." }
                    ]
                }
            ],
            "usage": {}
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        assert_eq!(output.text, "Part one.\n\nPart two.");
    }

    #[test]
    fn test_extract_multi_tool_call_response_shares_thought_signature() {
        let encrypted_content = "ENCRYPTED_BLOB_SHARED";
        let responses_json = json!({
            "id": "resp_multi_tool_reasoning",
            "output": [
                {
                    "type": "reasoning",
                    "summary": [
                        { "type": "summary_text", "text": "Need two tool calls." }
                    ],
                    "encrypted_content": encrypted_content
                },
                {
                    "type": "function_call",
                    "call_id": "call_one",
                    "name": "get_weather",
                    "arguments": "{\"city\": \"NYC\"}"
                },
                {
                    "type": "function_call",
                    "call_id": "call_two",
                    "name": "get_time",
                    "arguments": "{\"timezone\": \"UTC\"}"
                }
            ],
            "usage": {}
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        assert_eq!(output.tool_calls.len(), 2);
        for call in &output.tool_calls {
            assert_eq!(call.thought_signature.as_deref(), Some(encrypted_content));
        }
        assert_eq!(output.tool_calls[0].name, "get_weather");
        assert_eq!(output.tool_calls[1].name, "get_time");
    }

    #[test]
    fn test_extract_empty_arguments() {
        // Empty or missing arguments should parse to empty object
        let responses_json = json!({
            "id": "resp_empty_args",
            "output": [
                {
                    "type": "function_call",
                    "call_id": "call_empty",
                    "name": "no_args_tool",
                    "arguments": ""
                }
            ],
            "usage": {}
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        assert_eq!(output.tool_calls.len(), 1);
        assert_eq!(output.tool_calls[0].arguments, json!({}));
    }

    #[test]
    fn test_extract_reasoning_without_tool_call() {
        // Reasoning without tool call: summary -> thought, encrypted_content preserved but not attached
        let responses_json = json!({
            "id": "resp_reasoning_only",
            "output": [
                {
                    "type": "reasoning",
                    "summary": [
                        { "type": "summary_text", "text": "Analyzing the question..." }
                    ],
                    "encrypted_content": "ENCRYPTED_BLOB_ALONE"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        { "type": "output_text", "text": "Here's my response." }
                    ]
                }
            ],
            "usage": {}
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        assert_eq!(
            output.thought,
            Some("Analyzing the question...".to_string())
        );
        assert_eq!(output.text, "Here's my response.");
        // No tool call, so no thought_signature attached
        assert!(output.tool_calls.is_empty());
    }

    #[test]
    fn test_extract_text_and_reasoning() {
        // Message with both text and reasoning output
        let responses_json = json!({
            "id": "resp_text_reasoning",
            "output": [
                {
                    "type": "reasoning",
                    "summary": [
                        { "type": "summary_text", "text": "Let me think..." }
                    ]
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        { "type": "output_text", "text": "Final answer." }
                    ]
                }
            ],
            "usage": {}
        });

        let output =
            openai_extract_responses(&responses_json, &test_model()).expect("Should parse");

        assert_eq!(output.thought, Some("Let me think...".to_string()));
        assert_eq!(output.text, "Final answer.");
    }

    // ================================================================
    // Tests for streaming (t6)
    // ================================================================

    use harnx_core::abort::create_abort_signal;
    use tokio::sync::mpsc::unbounded_channel;

    /// Helper to create a test handler without needing a live server.
    fn test_handler() -> (
        crate::SseHandler,
        tokio::sync::mpsc::UnboundedReceiver<crate::SseEvent>,
    ) {
        let (tx, rx) = unbounded_channel();
        let handler = crate::SseHandler::new(tx, create_abort_signal());
        (handler, rx)
    }

    #[test]
    fn test_streaming_text_delta() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        // Simulate text delta event
        let data = json!({"delta": "Hello"});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_text.delta",
            &data,
        )
        .expect("Should handle");

        let (text, thought, calls, _usage) = handler.take();
        assert_eq!(text, "Hello");
        assert!(thought.is_none());
        assert!(calls.is_empty());
    }

    #[test]
    fn test_streaming_reasoning_delta() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        // Simulate reasoning delta event
        let data = json!({"delta": "Thinking..."});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.reasoning_summary_text.delta",
            &data,
        )
        .expect("Should handle");

        let (text, thought, calls, _usage) = handler.take();
        assert!(text.is_empty()); // Reasoning goes to thought buffer
        assert_eq!(thought, Some("Thinking...".to_string()));
        assert!(calls.is_empty());
    }

    #[test]
    fn test_streaming_tool_call_malformed_arguments_errors() {
        // Non-empty but malformed streamed arguments must surface an error,
        // not silently degrade to `{}` (matches the chat parser).
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        // 1. Function call item added
        let data = json!({
            "item": {
                "type": "function_call",
                "id": "fc_bad",
                "name": "get_weather",
                "call_id": "call_bad"
            }
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_item.added",
            &data,
        )
        .expect("Should handle");

        // 2. Malformed arguments delta (truncated / invalid JSON)
        let data = json!({
            "item_id": "fc_bad",
            "delta": "{\"city\":"
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.delta",
            &data,
        )
        .expect("Should handle");

        // 3. Arguments done -> finalize should error on the malformed buffer
        let data = json!({"item_id": "fc_bad"});
        let err = openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.done",
            &data,
        )
        .expect_err("Malformed streamed arguments should surface an error");

        let msg = err.to_string();
        assert!(
            msg.contains("non-JSON arguments"),
            "unexpected error message: {msg}"
        );
        assert!(
            msg.contains("get_weather"),
            "error should name the tool call: {msg}"
        );
    }

    #[test]
    fn test_streaming_tool_call_empty_arguments_default_object() {
        // Empty streamed arguments must still default to `{}` (unchanged behavior).
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        let data = json!({
            "item": {
                "type": "function_call",
                "id": "fc_empty",
                "name": "list_files",
                "call_id": "call_empty"
            }
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_item.added",
            &data,
        )
        .expect("Should handle");

        // No arguments delta arrives; finalize with an empty buffer.
        let data = json!({"item_id": "fc_empty"});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.done",
            &data,
        )
        .expect("Empty arguments should default to {} without error");

        let (_text, _thought, calls, _usage) = handler.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "list_files");
        assert_eq!(calls[0].arguments, json!({}));
    }

    #[test]
    fn test_streaming_function_call_full_sequence() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        // 1. Item added
        let data = json!({
            "item": {
                "type": "function_call",
                "id": "fc_123",
                "name": "get_weather",
                "call_id": "call_abc"
            }
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_item.added",
            &data,
        )
        .expect("Should handle");

        // 2. Arguments delta
        let data = json!({
            "item_id": "fc_123",
            "delta": "{\"city\":"
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.delta",
            &data,
        )
        .expect("Should handle");

        let data = json!({
            "item_id": "fc_123",
            "delta": " \"NYC\"}"
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.delta",
            &data,
        )
        .expect("Should handle");

        // 3. Arguments done
        let data = json!({"item_id": "fc_123"});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.done",
            &data,
        )
        .expect("Should handle");

        let (text, thought, calls, _usage) = handler.take();
        assert!(text.is_empty());
        assert!(thought.is_none());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "get_weather");
        assert_eq!(calls[0].id, Some("call_abc".to_string()));
        assert_eq!(calls[0].arguments, json!({"city": "NYC"}));
    }

    /// Stream a `delegate` call whose argument deltas join to `{"message":"ab"}`.
    fn stream_call_deltas(state: &mut ResponsesStreamState, handler: &mut crate::SseHandler) {
        let events = [
            (
                "response.output_item.added",
                json!({"item": {
                    "type": "function_call",
                    "id": "fc_1",
                    "name": "delegate",
                    "call_id": "call_1"
                }}),
            ),
            (
                "response.function_call_arguments.delta",
                json!({"item_id": "fc_1", "delta": "{\"message\":\"a"}),
            ),
            (
                "response.function_call_arguments.delta",
                json!({"item_id": "fc_1", "delta": "b\"}"}),
            ),
        ];
        for (event, data) in events {
            openai_handle_responses_event(state, handler, event, &data).expect("Should handle");
        }
    }

    #[test]
    fn streaming_tool_call_takes_arguments_from_the_event_that_finishes_it() {
        // The deltas join to "ab"; the complete string on the finishing event says "a b".
        let finishing_events = [
            (
                "response.function_call_arguments.done",
                json!({"item_id": "fc_1", "arguments": "{\"message\":\"a b\"}"}),
            ),
            (
                "response.output_item.done",
                json!({"item": {
                    "type": "function_call",
                    "id": "fc_1",
                    "name": "delegate",
                    "call_id": "call_1",
                    "arguments": "{\"message\":\"a b\"}"
                }}),
            ),
        ];
        for (event, data) in finishing_events {
            let (mut handler, _rx) = test_handler();
            let mut state = ResponsesStreamState::default();
            stream_call_deltas(&mut state, &mut handler);
            openai_handle_responses_event(&mut state, &mut handler, event, &data)
                .expect("Should handle");

            let (_text, _thought, calls, _usage) = handler.take();
            assert_eq!(calls.len(), 1, "{event}");
            assert_eq!(calls[0].arguments, json!({"message": "a b"}), "{event}");
        }
    }

    #[test]
    fn streaming_tool_call_keeps_streamed_arguments_when_final_string_is_empty() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();
        stream_call_deltas(&mut state, &mut handler);
        let data = json!({"item_id": "fc_1", "arguments": ""});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.done",
            &data,
        )
        .expect("Should handle");

        let (_text, _thought, calls, _usage) = handler.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].arguments, json!({"message": "ab"}));
    }

    #[test]
    fn test_streaming_response_error_surfaces_via_catch_error() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();
        let data = json!({
            "type": "response.failed",
            "response": {
                "error": {
                    "type": "server_error",
                    "message": "Responses failed"
                }
            }
        });

        let err = openai_handle_responses_event(&mut state, &mut handler, "response.failed", &data)
            .expect_err("response.failed should surface an LLM error");

        assert_eq!(
            err.to_string(),
            "Responses failed (type: server_error) (status: 500)"
        );
    }

    #[test]
    fn test_streaming_reasoning_and_tool_call() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        // 1. Reasoning item added
        let data = json!({
            "item": {
                "type": "reasoning",
                "id": "rs_1"
            }
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_item.added",
            &data,
        )
        .expect("Should handle");

        // 2. Reasoning delta
        let data = json!({"delta": "Analyzing..."});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.reasoning_summary_text.delta",
            &data,
        )
        .expect("Should handle");

        // 3. Reasoning done with encrypted_content
        let data = json!({
            "item": {
                "type": "reasoning",
                "id": "rs_1",
                "encrypted_content": "ENCRYPTED_BLOB"
            }
        });
        openai_handle_responses_event(&mut state, &mut handler, "response.output_item.done", &data)
            .expect("Should handle");

        // 4. Function call added
        let data = json!({
            "item": {
                "type": "function_call",
                "id": "fc_456",
                "name": "search",
                "call_id": "call_xyz"
            }
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_item.added",
            &data,
        )
        .expect("Should handle");

        // 5. Arguments delta + done
        let data = json!({
            "item_id": "fc_456",
            "delta": "{\"q\":\"test\"}"
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.delta",
            &data,
        )
        .expect("Should handle");

        let data = json!({"item_id": "fc_456"});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.done",
            &data,
        )
        .expect("Should handle");

        let (text, thought, calls, _usage) = handler.take();
        assert!(text.is_empty());
        assert_eq!(thought, Some("Analyzing...".to_string()));
        assert_eq!(calls.len(), 1);
        // Tool call should have encrypted_content as thought_signature
        assert_eq!(
            calls[0].thought_signature,
            Some("ENCRYPTED_BLOB".to_string())
        );
    }

    fn summary_and_encrypted_reasoning_events() -> [(&'static str, Value); 8] {
        [
            (
                "response.output_item.added",
                json!({"item": {"type": "reasoning", "id": "rs_summary"}}),
            ),
            (
                "response.reasoning_summary_text.delta",
                json!({"item_id": "rs_summary", "delta": "Analyzing "}),
            ),
            (
                "response.reasoning_summary_text.delta",
                json!({"item_id": "rs_summary", "delta": "the request."}),
            ),
            (
                "response.output_item.done",
                json!({"item": {
                    "type": "reasoning",
                    "id": "rs_summary",
                    "summary": [{"type": "summary_text", "text": "Analyzing the request."}],
                    "encrypted_content": "ENCRYPTED_SUMMARY_BLOB"
                }}),
            ),
            (
                "response.output_item.added",
                json!({"item": {
                    "type": "function_call", "id": "fc_summary",
                    "call_id": "call_summary", "name": "search"
                }}),
            ),
            (
                "response.function_call_arguments.delta",
                json!({"item_id": "fc_summary", "delta": "{\"q\":\"test\"}"}),
            ),
            (
                "response.function_call_arguments.done",
                json!({"item_id": "fc_summary"}),
            ),
            ("response.completed", json!({"response": {}})),
        ]
    }

    fn assert_streamed_summary_call(
        text: &str,
        thought: Option<&str>,
        calls: &[ToolCall],
        model: &Model,
    ) {
        use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance};

        assert_eq!(
            (text, thought, calls.len()),
            ("", Some("Analyzing the request."), 1)
        );
        let call = &calls[0];
        assert_eq!(
            (
                &call.arguments,
                call.thought_signature.as_deref(),
                &call.reasoning_provenance
            ),
            (
                &json!({"q": "test"}),
                Some("ENCRYPTED_SUMMARY_BLOB"),
                &Some(ReasoningProvenance {
                    protocol: ReasoningProtocol::OpenAiEncryptedReasoning,
                    model: Some(model.real_name().to_string()),
                })
            )
        );
    }

    #[test]
    fn test_streaming_summary_and_encrypted_reasoning_roundtrip() {
        let model = test_model();
        let (mut handler, mut rx) = test_handler();
        let mut state = ResponsesStreamState::for_model(&model);
        let events = summary_and_encrypted_reasoning_events();
        for (event_type, data) in events {
            openai_handle_responses_event(&mut state, &mut handler, event_type, &data).unwrap();
        }

        assert!(
            matches!(rx.try_recv().unwrap(), crate::SseEvent::Text(text) if text == "<think>\nAnalyzing ")
        );
        assert!(
            matches!(rx.try_recv().unwrap(), crate::SseEvent::Text(text) if text == "the request.")
        );
        let (text, thought, calls, _usage) = handler.take();
        assert_streamed_summary_call(&text, thought.as_deref(), &calls, &model);

        let body = openai_build_responses_body(
            ChatCompletionsData {
                messages: vec![Message::new(
                    MessageRole::Tool,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        calls
                            .into_iter()
                            .map(|call| ToolResult::new(call, json!({"ok": true})))
                            .collect(),
                        text,
                        thought,
                    )),
                )],
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: None,
            },
            &model,
            ResponsesInstructions::TopLevel,
        );
        assert_eq!(
            imported_items(&body, "reasoning"),
            vec![&json!({
                "type": "reasoning",
                "encrypted_content": "ENCRYPTED_SUMMARY_BLOB",
                "summary": [],
            })]
        );
        assert!(!body.to_string().contains("Analyzing the request."));
        assert_eq!(assert_matching_correlation_ids(&body), ["call_summary"]);
    }

    #[test]
    fn test_streaming_completed_without_usage_preserves_existing_usage() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();
        handler.set_usage(StreamingUsage {
            input_tokens: Some(11),
            output_tokens: Some(7),
            cached_tokens: Some(3),
            cache_write_tokens: Some(2),
        });

        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.completed",
            &json!({"response": {"usage": null}}),
        )
        .expect("usage-less completion should be ignored");

        let (_, _, _, usage) = handler.take();
        assert_usage(
            &usage,
            &CompletionTokenUsage {
                input_tokens: 11,
                output_tokens: 7,
                cached_tokens: 3,
                cache_write_tokens: 2,
            },
        );
    }

    #[test]
    fn test_streaming_usage_on_completed() {
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        // Response completed with usage
        let data = json!({
            "response": {
                "id": "resp_123",
                "usage": {
                    "input_tokens": 100,
                    "output_tokens": 50,
                    "input_tokens_details": {
                        "cached_tokens": 20,
                        "cache_creation_tokens": 10
                    }
                }
            }
        });
        openai_handle_responses_event(&mut state, &mut handler, "response.completed", &data)
            .expect("Should handle");

        let (_text, _thought, _calls, usage) = handler.take();
        assert_usage(
            &usage,
            &CompletionTokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cached_tokens: 20,
                cache_write_tokens: 10,
            },
        );
    }

    #[test]
    fn test_streaming_full_response_sequence() {
        // Test a complete streaming sequence: text + tool call + usage
        let (mut handler, _rx) = test_handler();
        let mut state = ResponsesStreamState::default();

        // 1. Text delta
        let data = json!({"delta": "Let me "});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_text.delta",
            &data,
        )
        .expect("Should handle");

        let data = json!({"delta": "help you."});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_text.delta",
            &data,
        )
        .expect("Should handle");

        // 2. Tool call added
        let data = json!({
            "item": {
                "type": "function_call",
                "id": "fc_789",
                "name": "calculate",
                "call_id": "call_calc"
            }
        });
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.output_item.added",
            &data,
        )
        .expect("Should handle");

        // 3. Arguments
        let data = json!({"item_id": "fc_789", "delta": "{\"x\":1,\"y\":2}"});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.delta",
            &data,
        )
        .expect("Should handle");

        let data = json!({"item_id": "fc_789"});
        openai_handle_responses_event(
            &mut state,
            &mut handler,
            "response.function_call_arguments.done",
            &data,
        )
        .expect("Should handle");

        // 4. Completed
        let data = json!({
            "response": {
                "id": "resp_final",
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 20
                }
            }
        });
        openai_handle_responses_event(&mut state, &mut handler, "response.completed", &data)
            .expect("Should handle");

        let (text, thought, calls, usage) = handler.take();
        assert_eq!(text, "Let me help you.");
        assert!(thought.is_none());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "calculate");
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 20);
    }

    // ================================================================
    // Tests for reasoning replay (t5)
    // ================================================================

    #[test]
    fn test_reasoning_replay_with_signature() {
        // Tool-call history with thought_signature -> reasoning input item emitted
        let tool_call = openai_reasoning_call(
            "get_weather",
            json!({"location": "SF"}),
            Some("call_123"),
            "ENCRYPTED_BLOB_456",
        );
        let tool_result = ToolResult::new(tool_call, serde_json::json!({"temp": 72}));

        let data = ChatCompletionsData {
            messages: vec![
                Message::new(
                    MessageRole::User,
                    MessageContent::Text("What's the weather?".into()),
                ),
                Message::new(
                    MessageRole::Assistant,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        vec![tool_result],
                        "".into(),
                        None,
                    )),
                ),
            ],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        let input = body["input"].as_array().expect("Should have input array");
        assert!(
            input.len() >= 3,
            "Should have user message + reasoning + function_call + function_call_output"
        );

        // First item should be user message
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[0]["role"], "user");

        // Second item should be reasoning input (BEFORE function_call)
        let reasoning_item = &input[1];
        assert_eq!(reasoning_item["type"], "reasoning");
        assert_eq!(reasoning_item["encrypted_content"], "ENCRYPTED_BLOB_456");
        assert_eq!(reasoning_item["summary"], json!([]));

        // Third item should be function_call
        let fc = &input[2];
        assert_eq!(fc["type"], "function_call");
        assert_eq!(fc["call_id"], "call_123");
        assert_eq!(fc["name"], "get_weather");

        // Fourth item should be function_call_output
        let fco = &input[3];
        assert_eq!(fco["type"], "function_call_output");
        assert_eq!(fco["call_id"], "call_123");
    }

    #[test]
    fn test_reasoning_replay_without_signature() {
        // Tool-call history WITHOUT thought_signature -> NO reasoning input item
        let tool_call = ToolCall::new(
            "get_weather".into(),
            serde_json::json!({"location": "SF"}),
            Some("call_789".into()),
            None, // No thought_signature
        );
        let tool_result = ToolResult::new(tool_call, serde_json::json!({"temp": 72}));

        let data = ChatCompletionsData {
            messages: vec![
                Message::new(
                    MessageRole::User,
                    MessageContent::Text("What's the weather?".into()),
                ),
                Message::new(
                    MessageRole::Assistant,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        vec![tool_result],
                        "".into(),
                        None,
                    )),
                ),
            ],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        let input = body["input"].as_array().expect("Should have input array");

        // Should have user message + function_call + function_call_output (NO reasoning item)
        assert_eq!(
            input.len(),
            3,
            "Should have user message + function_call + function_call_output, NO reasoning item"
        );

        // First item should be user message
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[0]["role"], "user");

        // Second item should be function_call (NO reasoning item)
        assert_eq!(input[1]["type"], "function_call");

        // Third item should be function_call_output
        assert_eq!(input[2]["type"], "function_call_output");
    }

    #[test]
    fn test_reasoning_replay_first_signature_used() {
        // Multiple tool_results: first non-empty signature is used
        let tool_call1 =
            openai_reasoning_call("tool1", json!({}), Some("call_1"), "FIRST_ENCRYPTED_BLOB");
        let tool_call2 =
            openai_reasoning_call("tool2", json!({}), Some("call_2"), "SECOND_ENCRYPTED_BLOB");
        let tool_result1 = ToolResult::new(tool_call1, serde_json::json!({}));
        let tool_result2 = ToolResult::new(tool_call2, serde_json::json!({}));

        let data = ChatCompletionsData {
            messages: vec![
                Message::new(MessageRole::User, MessageContent::Text("Hi".into())),
                Message::new(
                    MessageRole::Assistant,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        vec![tool_result1, tool_result2],
                        "".into(),
                        None,
                    )),
                ),
            ],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        let input = body["input"].as_array().expect("Should have input array");

        // Find reasoning item
        let reasoning_item = input.iter().find(|item| item["type"] == "reasoning");
        assert!(reasoning_item.is_some(), "Should have reasoning item");
        assert_eq!(
            reasoning_item.unwrap()["encrypted_content"],
            "FIRST_ENCRYPTED_BLOB",
            "Should use first non-empty signature"
        );
    }

    // STORE-OVERRIDE TESTS (t9 requirement)
    // Note: Model patches are applied BEFORE the body builder by the caller
    // (in openai.rs via client.rs patch_request_data). The body builder
    // always emits store:false; patches can override it. This unit test
    // verifies that the caller-level patch integration works correctly.
    //
    // The integration is tested in harnx-core/src/model.rs via
    // extract_patches_for_selects_chat_or_responses_by_endpoint, which
    // proves that patches.responses is selected for responses endpoint.
    //
    // For a full end-to-end test, see Task A in openai_responses_e2e.rs
    // which verifies that the body sent to /v1/responses has store:false.

    // STORE-OVERRIDE UNIT TEST: Apply jaq patch to override store default
    #[test]
    fn test_store_override_via_jaq_patch() {
        use harnx_core::jaq;

        // Build default body
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);

        // Verify store:false default
        assert_eq!(body["store"], false, "store should default to false");

        // Apply the patch that model aliases use
        let patches = vec![".body.store = true".to_string()];
        let body_json = json!({ "body": body });
        let patched = jaq::eval_filters_strict(&patches, body_json).expect("patch should apply");

        // Verify store:true after patch
        assert_eq!(
            patched
                .get("body")
                .and_then(|b| b.get("store"))
                .and_then(|s| s.as_bool()),
            Some(true),
            "store should be true after applying patch"
        );
    }

    // STORE-OVERRIDE UNIT TEST: Verify responses-specific patches are selected
    #[test]
    fn test_responses_patch_selection() {
        use harnx_core::model::{ModelType, RequestPatches};

        // The endpoint selection logic is tested in harnx-core/src/model.rs
        // via extract_patches_for_selects_chat_or_responses_by_endpoint.
        // Here we verify the jaq evaluation for responses-specific patches.

        let patches_config = RequestPatches {
            chat_completions: Some(vec![".body.chat = true".to_string()]),
            responses: Some(vec![".body.responses = true".to_string()]),
            embeddings: None,
            rerank: None,
        };

        // Select patches for responses endpoint
        let responses_patches =
            ModelType::Chat.extract_patches_for(&patches_config, Some("responses"));

        // Verify responses patches are selected
        assert!(responses_patches.is_some(), "Should have responses patches");
        let patches = responses_patches.unwrap();
        assert_eq!(patches.len(), 1, "Should have one responses patch");

        // Apply patch
        let body = json!({ "store": false });
        let body_json = json!({ "body": body });
        let patched = harnx_core::jaq::eval_filters_strict(patches, body_json)
            .expect("responses patch should apply");

        assert_eq!(
            patched.get("body").and_then(|b| b.get("responses")),
            Some(&json!(true)),
            "responses patch should take effect"
        );

        // Verify chat_completions patches are NOT selected
        let chat_patches = ModelType::Chat.extract_patches_for(&patches_config, None);
        assert!(
            chat_patches.is_some(),
            "Should have chat_completions patches"
        );
        let chat_p = chat_patches.unwrap();
        assert_eq!(chat_p.len(), 1, "Should have one chat_completions patch");
        assert!(
            chat_p[0].contains("chat"),
            "Should use chat_completions patch"
        );
    }

    #[test]
    fn test_responses_patch_field_in_body() {
        // Verify store:false default and include array
        let data = ChatCompletionsData {
            messages: vec![Message::new(
                MessageRole::User,
                MessageContent::Text("Hi".into()),
            )],
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };

        let body =
            openai_build_responses_body(data, &test_model(), ResponsesInstructions::TopLevel);
        // Verify store:false default
        assert_eq!(body["store"], false, "store should default to false");
        // Verify include contains reasoning.encrypted_content
        let include = body["include"]
            .as_array()
            .expect("Should have include array");
        assert!(include.contains(&json!("reasoning.encrypted_content")));
    }

    // STREAMING ORDERING UNIT TESTS: Verify encrypted_content attaches regardless of event order

    /// Test: Normal order - reasoning.output_item.done arrives BEFORE function_call_arguments.done.
    /// The encrypted_content should be available and attached immediately.
    #[test]
    fn test_streaming_normal_order_reasoning_before_tool() {
        use super::*;
        use crate::SseMmessage;
        use harnx_core::abort::create_abort_signal;
        use tokio::sync::mpsc;

        let (tx, _rx) = mpsc::unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let mut state = ResponsesStreamState::default();

        // 1. Reasoning item added
        let event1 = SseMmessage {
            event: "response.output_item.added".to_string(),
            data: r#"{"item":{"type":"reasoning","id":"rs_123"}}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event1).unwrap();

        // 2. Reasoning done with encrypted_content
        let event2 = SseMmessage {
            event: "response.output_item.done".to_string(),
            data: r#"{"item":{"type":"reasoning","id":"rs_123","encrypted_content":"ENCRYPTED_BLOB_ABC"}}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event2).unwrap();
        assert_eq!(
            state.encrypted_content,
            Some("ENCRYPTED_BLOB_ABC".to_string()),
            "encrypted_content should be captured after reasoning.output_item.done"
        );

        // 3. Function call added
        let event3 = SseMmessage {
            event: "response.output_item.added".to_string(),
            data: r#"{"item":{"type":"function_call","id":"fc_456","name":"test_tool","call_id":"call_789"}}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event3).unwrap();

        // 4. Function call arguments delta
        let event4 = SseMmessage {
            event: "response.function_call_arguments.delta".to_string(),
            data: r#"{"item_id":"fc_456","delta":"{\"arg\":1}"}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event4).unwrap();

        // 5. Function call arguments done - should attach encrypted_content
        let event5 = SseMmessage {
            event: "response.function_call_arguments.done".to_string(),
            data: r#"{"item_id":"fc_456"}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event5).unwrap();

        // Verify tool call has thought_signature
        let calls = handler.tool_calls();
        assert_eq!(calls.len(), 1, "Should have one tool call");
        assert_eq!(
            calls[0].thought_signature,
            Some("ENCRYPTED_BLOB_ABC".to_string()),
            "Tool call should have thought_signature from reasoning"
        );
    }

    /// Test: Reversed order - function_call_arguments.done arrives BEFORE reasoning.output_item.done.
    /// This is the bug case: when tool call is finalized before reasoning arrives,
    /// the encrypted_content should be attached at response.completed.
    #[test]
    fn test_streaming_reversed_order_tool_before_reasoning() {
        use super::*;
        use crate::SseMmessage;
        use harnx_core::abort::create_abort_signal;
        use tokio::sync::mpsc;

        let (tx, _rx) = mpsc::unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let mut state = ResponsesStreamState::default();

        // 1. Reasoning item added
        let event1 = SseMmessage {
            event: "response.output_item.added".to_string(),
            data: r#"{"item":{"type":"reasoning","id":"rs_123"}}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event1).unwrap();

        // 2. Function call added
        let event2 = SseMmessage {
            event: "response.output_item.added".to_string(),
            data: r#"{"item":{"type":"function_call","id":"fc_456","name":"test_tool","call_id":"call_789"}}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event2).unwrap();

        // 3. Function call arguments delta
        let event3 = SseMmessage {
            event: "response.function_call_arguments.delta".to_string(),
            data: r#"{"item_id":"fc_456","delta":"{\"arg\":1}"}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event3).unwrap();

        // 4. Function call arguments done - encrypted_content NOT yet available
        let event4 = SseMmessage {
            event: "response.function_call_arguments.done".to_string(),
            data: r#"{"item_id":"fc_456"}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event4).unwrap();

        // At this point, tool call should have NO thought_signature
        let calls = handler.tool_calls();
        assert_eq!(calls.len(), 1, "Should have one tool call");
        assert!(
            calls[0].thought_signature.is_none(),
            "Tool call should NOT have thought_signature yet (reasoning not arrived)"
        );

        // 5. Reasoning done with encrypted_content - arrives AFTER tool call finalized
        let event5 = SseMmessage {
            event: "response.output_item.done".to_string(),
            data: r#"{"item":{"type":"reasoning","id":"rs_123","encrypted_content":"ENCRYPTED_BLOB_XYZ"}}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event5).unwrap();
        assert_eq!(
            state.encrypted_content,
            Some("ENCRYPTED_BLOB_XYZ".to_string()),
            "encrypted_content should be captured from late reasoning"
        );

        // 6. Response completed - should attach late encrypted_content
        let event6 = SseMmessage {
            event: "response.completed".to_string(),
            data: r#"{"response":{"usage":{"input_tokens":10,"output_tokens":20,"input_tokens_details":{"cached_tokens":5}}}}"#.to_string(),
        };
        handle_responses_sse_message(&mut state, &mut handler, &event6).unwrap();

        // Verify tool call now has thought_signature attached at response.completed
        let calls = handler.tool_calls();
        assert_eq!(calls.len(), 1, "Should still have one tool call");
        assert_eq!(
            calls[0].thought_signature,
            Some("ENCRYPTED_BLOB_XYZ".to_string()),
            "Tool call should have thought_signature attached at response.completed"
        );
    }

    #[test]
    fn openai_responses_producers_tag_provenance_in_all_capture_paths() {
        use harnx_core::abort::create_abort_signal;
        use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance};
        use tokio::sync::mpsc::unbounded_channel;

        let model = Model::new("openai", "gpt-provenance-model");
        let response = json!({
            "id": "resp_provenance",
            "output": [
                {"type": "reasoning", "encrypted_content": "non-stream-sig"},
                {"type": "function_call", "call_id": "call_non_stream", "name": "tool", "arguments": "{}"}
            ]
        });
        let output = openai_extract_responses(&response, &model).unwrap();
        let expected = Some(ReasoningProvenance {
            protocol: ReasoningProtocol::OpenAiEncryptedReasoning,
            model: Some("gpt-provenance-model".to_string()),
        });
        assert_eq!(output.tool_calls[0].reasoning_provenance, expected);

        let (tx, _rx) = unbounded_channel();
        let mut handler = SseHandler::new(tx, create_abort_signal());
        let mut state = ResponsesStreamState::for_model(&model);
        state.encrypted_content = Some("stream-sig".to_string());
        state.pending_tool_calls.insert(
            "fc_stream".to_string(),
            PendingToolCall {
                name: "tool".to_string(),
                arguments: "{}".to_string(),
                call_id: Some("call_stream".to_string()),
            },
        );
        responses_finalize_tool_call(&mut state, &mut handler, "fc_stream").unwrap();
        assert_eq!(handler.tool_calls()[0].reasoning_provenance, expected);

        let (tx, _rx) = unbounded_channel();
        let mut late_handler = SseHandler::new(tx, create_abort_signal());
        late_handler
            .tool_call(ToolCall::new(
                "late_tool".to_string(),
                json!({}),
                Some("call_late".to_string()),
                None,
            ))
            .unwrap();
        let mut late_state = ResponsesStreamState::for_model(&model);
        late_state.encrypted_content = Some("late-stream-sig".to_string());
        responses_completed(&mut late_state, &mut late_handler, &json!({}));
        assert_eq!(late_handler.tool_calls()[0].reasoning_provenance, expected);
        assert_eq!(
            late_handler.tool_calls()[0].thought_signature.as_deref(),
            Some("late-stream-sig")
        );
    }

    fn imported_tool_message(call: ToolCall) -> Message {
        Message::new(
            MessageRole::Tool,
            MessageContent::ToolCalls(MessageContentToolCalls::new(
                vec![ToolResult::new(call, json!({"ok": true}))],
                String::new(),
                Some("foreign thought".to_string()),
            )),
        )
    }

    fn imported_history_body(calls: Vec<ToolCall>) -> Value {
        let messages = calls
            .into_iter()
            .enumerate()
            .flat_map(|(index, call)| {
                [
                    Message::new(
                        MessageRole::User,
                        MessageContent::Text(format!("request {index}")),
                    ),
                    imported_tool_message(call),
                ]
            })
            .collect();
        openai_build_responses_body(
            ChatCompletionsData {
                messages,
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: None,
            },
            &test_model(),
            ResponsesInstructions::TopLevel,
        )
    }

    fn imported_items<'a>(body: &'a Value, item_type: &str) -> Vec<&'a Value> {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == item_type)
            .collect()
    }

    fn assert_imported_without_reasoning(body: &Value, signature: &str) {
        assert!(imported_items(body, "reasoning").is_empty());
        assert!(!body.to_string().contains(signature));
    }

    fn assert_matching_correlation_ids(body: &Value) -> Vec<String> {
        let calls = imported_items(body, "function_call");
        let outputs = imported_items(body, "function_call_output");
        assert_eq!(calls.len(), outputs.len());
        assert!(calls.iter().all(|call| call.get("id").is_none()));
        let call_ids: Vec<String> = calls
            .iter()
            .map(|call| call["call_id"].as_str().unwrap().to_string())
            .collect();
        let output_ids: Vec<String> = outputs
            .iter()
            .map(|output| output["call_id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(call_ids, output_ids);
        assert!(call_ids.iter().all(|id| !id.is_empty()));
        call_ids
    }

    #[test]
    fn openai_builder_imports_anthropic_history_without_reasoning_item() {
        let call = reasoning_call(
            "ClaudeTool",
            json!({}),
            TestReasoning {
                id: Some("claude-call"),
                signature: "claude-signature",
                protocol: harnx_core::tool::ReasoningProtocol::AnthropicThinking,
                model: "claude-sonnet",
            },
        );
        let body = imported_history_body(vec![call]);
        assert_imported_without_reasoning(&body, "claude-signature");
        assert_eq!(assert_matching_correlation_ids(&body), ["claude-call"]);
    }

    #[test]
    fn openai_builder_synthesizes_matching_unique_ids_for_gemini_history() {
        use std::collections::HashSet;

        let gemini_call = |name, signature| {
            reasoning_call(
                name,
                json!({}),
                TestReasoning {
                    id: None,
                    signature,
                    protocol: harnx_core::tool::ReasoningProtocol::GeminiThoughtSignature,
                    model: "gemini-2.5-pro",
                },
            )
        };
        let body = imported_history_body(vec![
            gemini_call("GeminiOne", "gemini-signature-1"),
            gemini_call("GeminiTwo", "gemini-signature-2"),
        ]);
        assert_imported_without_reasoning(&body, "gemini-signature-1");
        assert_imported_without_reasoning(&body, "gemini-signature-2");
        let ids = assert_matching_correlation_ids(&body);
        assert_eq!(ids.len(), 2);
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
    }

    #[test]
    fn openai_builder_omits_cross_model_encrypted_reasoning() {
        let call = reasoning_call(
            "TerraTool",
            json!({}),
            TestReasoning {
                id: Some("terra-call"),
                signature: "terra-encrypted",
                protocol: harnx_core::tool::ReasoningProtocol::OpenAiEncryptedReasoning,
                model: "gpt-5.6-terra",
            },
        );
        let body = imported_history_body(vec![call]);
        assert_imported_without_reasoning(&body, "terra-encrypted");
        assert_eq!(assert_matching_correlation_ids(&body), ["terra-call"]);
    }

    #[test]
    fn openai_builder_imports_legacy_history_without_reasoning_item() {
        let legacy: ToolCall = serde_json::from_str(
            r#"{"name":"Legacy","arguments":{},"id":"legacy-call","thought_signature":"legacy-signature"}"#,
        )
        .unwrap();
        let body = imported_history_body(vec![legacy]);
        assert_imported_without_reasoning(&body, "legacy-signature");
        assert_eq!(assert_matching_correlation_ids(&body), ["legacy-call"]);
    }

    #[test]
    fn openai_builder_omits_summary_only_reasoning_without_encrypted_content() {
        let model = test_model();
        for provenance in [None, Some(openai_reasoning_provenance(model.real_name()))] {
            let call = ToolCall::new(
                "SummaryOnlyTool".to_string(),
                json!({}),
                Some("summary-only-call".to_string()),
                None,
            )
            .with_provenance(provenance);
            let body = imported_history_body(vec![call]);
            assert!(imported_items(&body, "reasoning").is_empty());
            assert!(!body.to_string().contains("foreign thought"));
            assert_eq!(
                assert_matching_correlation_ids(&body),
                ["summary-only-call"]
            );
        }
    }

    #[test]
    fn openai_builder_replays_same_model_reasoning_verbatim() {
        use harnx_core::message::MessageContentToolCalls;

        let call = openai_reasoning_call(
            "NativeTool",
            json!({}),
            Some("native-call"),
            "native-encrypted-content",
        );
        let body = openai_build_responses_body(
            ChatCompletionsData {
                messages: vec![Message::new(
                    MessageRole::Tool,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        vec![ToolResult::new(call, json!({"ok": true}))],
                        String::new(),
                        Some("native thought".to_string()),
                    )),
                )],
                temperature: None,
                top_p: None,
                functions: None,
                stream: false,
                attachments_dir: None,
            },
            &test_model(),
            ResponsesInstructions::TopLevel,
        );
        let reasoning = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["type"] == "reasoning")
            .unwrap();
        assert_eq!(reasoning["encrypted_content"], "native-encrypted-content");
    }
}
