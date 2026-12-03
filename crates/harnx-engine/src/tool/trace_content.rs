//! Opt-in tool content on the leaf `execute_tool` span (#3192).
//!
//! With tool-content capture on, the span a leaf dispatch opens in
//! `call_tool_with_tracing` records `gen_ai.tool.call.arguments` when the
//! dispatch starts and `gen_ai.tool.call.result` once the leaf result has been
//! materialized, so the span stays open until then. The recorded arguments are
//! the ones the caller issued (the model for its own calls, including through
//! a middleware `call_next`; the script for `tools.*` inner calls), never the
//! arguments a middleware rewrote them into. `harnx.tool.arguments_modified`
//! says when the two differ. With capture off nothing here serializes,
//! clones or holds the span.

use harnx_core::tool::{ToolError, ToolProviderOutput};
use harnx_core::trace_capture::{
    attr, record_content, redact_tool_arguments, redact_tool_value, serialized_len, shrink,
    visible_len, Redacted, ShrinkPolicy, TraceContentCapture, EXCLUDED,
};
use serde_json::Value;
use tracing::Span;

use super::ToolMiddlewareOutcome;

/// Set to `true` when the dispatched arguments differ from the recorded ones.
pub(super) const ARGUMENTS_MODIFIED: &str = "harnx.tool.arguments_modified";

/// The arguments of one leaf dispatch.
pub(super) struct LeafArguments<'a> {
    /// What the provider receives.
    pub dispatched: Value,
    /// What the span records: the arguments the caller issued before any
    /// middleware rewrote them.
    pub issued: &'a Value,
}

/// A leaf dispatch's provider output, plus the span still waiting for its
/// materialized result.
pub(super) struct LeafDispatch {
    pub output: Result<ToolProviderOutput, ToolError>,
    pub trace: ToolContentTrace,
}

impl LeafDispatch {
    /// Output of a dispatch that opened no tool span.
    pub(super) fn untraced(output: Result<ToolProviderOutput, ToolError>) -> Self {
        Self {
            output,
            trace: ToolContentTrace::default(),
        }
    }
}

/// Handle on a leaf span that records tool content. Empty when capture is off
/// or the span isn't exported.
#[derive(Default)]
pub(super) struct ToolContentTrace(Option<ActiveTrace>);

struct ActiveTrace {
    span: Span,
    max_bytes: usize,
    excluded: bool,
}

impl ToolContentTrace {
    /// Record the arguments on `span`, a freshly opened leaf span for
    /// `tool_name`, and keep a handle for the result when capture is on.
    pub(super) fn start(span: &Span, tool_name: &str, arguments: &LeafArguments<'_>) -> Self {
        if span.is_disabled() {
            return Self(None);
        }
        let capture = TraceContentCapture::current();
        if !capture.tool_content {
            return Self(None);
        }
        let active = ActiveTrace {
            span: span.clone(),
            max_bytes: capture.max_bytes,
            excluded: capture.is_excluded_tool(tool_name),
        };
        if arguments.dispatched != *arguments.issued {
            span.record(ARGUMENTS_MODIFIED, true);
        }
        active.record(attr::TOOL_CALL_ARGUMENTS, arguments.issued);
        Self(Some(active))
    }

    /// Record the materialized leaf result of a completed dispatch. Fatal and
    /// suspended outcomes have no result to record.
    ///
    /// Every result, whether or not the dispatch was lossless (inner and
    /// operator calls keep their raw output at runtime), goes through the same
    /// binary placeholders as the chat span, plus omission of actual
    /// user-only result UI. `null` stays `null`.
    // qual:allow(iosp) — Explicit engine provenance selects which result carriage is projected.
    pub(super) fn record_outcome(&self, outcome: &Result<ToolMiddlewareOutcome, ToolError>) {
        let (Some(active), Ok(ToolMiddlewareOutcome::Completed(completed))) = (&self.0, outcome)
        else {
            return;
        };
        if completed.image_error_wrapped {
            active.record_image_error(&completed.result.output);
        } else {
            active.record(attr::TOOL_CALL_RESULT, &completed.result.output);
        }
    }
}

impl ActiveTrace {
    // qual:allow(iosp) — an excluded tool's value is replaced before shrinking.
    fn record(&self, attr: &str, value: &Value) {
        let redacted = if self.excluded {
            Redacted {
                value: Value::String(EXCLUDED.to_owned()),
                // Measured without user-only blocks, so a lossless result's
                // private UI isn't represented even by size.
                original_bytes: if attr == attr::TOOL_CALL_ARGUMENTS {
                    serialized_len(value)
                } else {
                    visible_len(value)
                },
            }
        } else if attr == attr::TOOL_CALL_ARGUMENTS {
            redact_tool_arguments(value)
        } else {
            redact_tool_value(value)
        };
        self.record_projected(attr, redacted);
    }

    /// Only materialization can mark this wrapper. Apply result UI policy to
    /// its original carriage without treating tool-authored nested JSON as UI.
    // qual:allow(iosp) — Count wrapper plus visible original before replacing its known carriage.
    fn record_image_error(&self, output: &Value) {
        let original = &output["original_output"];
        let redacted = redact_tool_value(original);
        let original_bytes =
            serialized_len(output) - serialized_len(original) + redacted.original_bytes;
        let mut value = output.clone();
        value["original_output"] = redacted.value;
        self.record_projected(
            attr::TOOL_CALL_RESULT,
            Redacted {
                value,
                original_bytes,
            },
        );
    }

    // qual:allow(iosp) — Apply named exclusion before size shrinking and recording.
    fn record_projected(&self, attr: &str, mut redacted: Redacted) {
        if self.excluded {
            redacted.value = Value::String(EXCLUDED.to_owned());
        }
        let shrunk = shrink(redacted.value, ShrinkPolicy::ToolValue, self.max_bytes);
        record_content(&self.span, attr, redacted.original_bytes, &shrunk);
    }
}
