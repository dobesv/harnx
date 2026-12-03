//! Opt-in prompt and reply content on the chat (`llm_request`) span.
//!
//! When [`TraceContentCapture`] turns LLM input on, the span records
//! `gen_ai.system_instructions`, `gen_ai.input.messages` and
//! `gen_ai.tool.definitions`; when it turns LLM output on, a successful
//! request records `gen_ai.output.messages`. Each is a GenAI semconv JSON
//! string fitted under the byte cap, with its `harnx.<attr>.*` companions
//! (see `harnx_core::trace_capture`). With capture off, or on a disabled
//! span, nothing is projected or serialized.
//!
//! Compaction supplies a trace-only message copy with named credential tools
//! excluded before flattening. Title generation withholds its flattened input.

mod project;

use harnx_client::ChatCompletionsData;
use harnx_core::message::Message;
use harnx_core::tool::ToolCall;
use harnx_core::trace_capture::{attr, record_value, TraceContentCapture};
use std::future::Future;
use tracing::Span;

use project::Projection;

/// What the chat span records as a request's input messages instead of the
/// messages the request sends.
#[derive(Debug, Clone)]
pub enum TraceInput {
    /// Record these messages. They must be the request's messages with
    /// excluded tools already removed.
    Messages(Vec<Message>),
    /// Record no system instructions or input messages.
    Withheld,
}

tokio::task_local! {
    static TRACE_INPUT: TraceInput;
}

/// Run `future` with every chat request it sends recording `input` in place
/// of its own messages. Tool definitions and the reply are unaffected.
pub async fn with_trace_input<F: Future>(input: TraceInput, future: F) -> F::Output {
    TRACE_INPUT.scope(input, future).await
}

/// The model's reply as the chat span records it.
pub(crate) struct Reply<'a> {
    pub(crate) text: &'a str,
    pub(crate) thought: Option<&'a str>,
    pub(crate) tool_calls: &'a [ToolCall],
}

/// Record what `data` sends to the model, if LLM input capture is on.
/// Call before the request consumes `data`.
pub(crate) fn record_input(span: &Span, data: &ChatCompletionsData) {
    if span.is_disabled() {
        return;
    }
    let capture = TraceContentCapture::current();
    if !capture.llm_input {
        return;
    }
    let projected = TRACE_INPUT
        .try_with(|input| match input {
            TraceInput::Messages(messages) => Some(project::input(&capture, messages)),
            TraceInput::Withheld => None,
        })
        .unwrap_or_else(|_| Some(project::input(&capture, &data.messages)));
    if let Some((instructions, messages)) = projected {
        if let Some(instructions) = instructions {
            record(span, &capture, attr::SYSTEM_INSTRUCTIONS, instructions);
        }
        record(span, &capture, attr::INPUT_MESSAGES, messages);
    }
    if let Some(functions) = &data.functions {
        let definitions = project::tool_definitions(functions);
        record(span, &capture, attr::TOOL_DEFINITIONS, definitions);
    }
}

/// Record the model's reply, if LLM output capture is on. Only for a
/// request that succeeded: a cancelled or failed request's partial reply is
/// left out.
pub(crate) fn record_output(span: &Span, reply: &Reply<'_>) {
    if span.is_disabled() {
        return;
    }
    let capture = TraceContentCapture::current();
    if !capture.llm_output {
        return;
    }
    let messages = project::output(&capture, reply);
    record(span, &capture, attr::OUTPUT_MESSAGES, messages);
}

fn record(span: &Span, capture: &TraceContentCapture, attr: &str, projection: Projection) {
    record_value(
        span,
        attr,
        projection.value,
        projection.original_bytes,
        capture.max_bytes,
    );
}

#[cfg(test)]
mod tests;
