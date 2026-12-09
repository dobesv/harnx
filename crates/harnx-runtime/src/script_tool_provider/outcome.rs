use anyhow::anyhow;
use harnx_core::partial_result::error_with_partial_result;
use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};
use harnx_core::script_tool::ScriptToolOutput;
use harnx_core::tool::{ToolError, ToolProviderOutput};
use serde_json::{json, Value};

use crate::bash_inner::{InnerTraceEntry, InnerTraceStatus};

/// Marker appended to `output: text` results whose stdout was cut by the
/// backend capture cap, so the model can tell partial output from complete.
pub(super) const STDOUT_TRUNCATION_MARKER: &str =
    "[stdout truncated at the script output cap; discarded output is unavailable]";

/// The run's inner-call trace, captured from the run's `InnerCallRun` after
/// the body finished. Carried into failure payloads with the same fields the
/// `bash` tool reports, so a failed script tool is as diagnosable as a failed
/// `bash` script.
#[derive(Default)]
pub(super) struct ScriptToolTrace {
    /// Finalized trace entries in start order.
    pub(super) entries: Vec<InnerTraceEntry>,
    /// Entries dropped by the trace retention cap; only the count survives.
    pub(super) dropped: usize,
    /// First failed call, kept even when its trace row was dropped.
    pub(super) first_failed: Option<InnerTraceEntry>,
}

/// One finished script-tool run, classified per R7 and decision 7.
pub(super) struct ScriptToolOutcome {
    pub(super) name: String,
    pub(super) output: ScriptToolOutput,
    /// The caller is a script that reads `structuredContent`
    /// (`ToolCallOrigin::structured_result`); a model or a script tool's
    /// Python body gets the direct-call shape.
    pub(super) structured_result: bool,
    pub(super) timeout_secs: u64,
    pub(super) result: harnx_script::ScriptRun,
    pub(super) aborted: bool,
    pub(super) trace: ScriptToolTrace,
    /// Why a Python body stopped the host: a terminal `InnerOutcome::Fatal`
    /// records its message before calling `ScriptControl::stop()`, and this
    /// carries it into the failure message and payload. Bash bodies report
    /// their fatal through `ScriptRun.error`, so this stays `None` there.
    pub(super) host_stop: Option<String>,
}

impl ScriptToolOutcome {
    fn status(&self) -> &'static str {
        if self.aborted {
            return "cancelled";
        }
        match self.result.status {
            harnx_script::ScriptStatus::Ok => "ok",
            harnx_script::ScriptStatus::Error => "error",
            harnx_script::ScriptStatus::TimedOut => "timed_out",
            harnx_script::ScriptStatus::Cancelled => "cancelled",
            harnx_script::ScriptStatus::Stopped => "stopped",
        }
    }

    pub(super) fn succeeded(&self) -> bool {
        !self.aborted
            && self.result.status == harnx_script::ScriptStatus::Ok
            && self.result.exit_code == 0
    }

    /// Sanitize and bound one captured stream for the result payload.
    fn bounded_stream(text: &str) -> String {
        truncate_output(&sanitize_output_text(text), &TruncateOpts::default())
    }

    /// The status half of the failure message (R7).
    pub(super) fn status_message(&self) -> String {
        if self.aborted || self.result.status == harnx_script::ScriptStatus::Cancelled {
            return format!("script tool '{}' was cancelled", self.name);
        }
        match self.result.status {
            harnx_script::ScriptStatus::TimedOut => format!(
                "script tool '{}' timed out after {timeout_secs}s",
                self.name,
                timeout_secs = self.timeout_secs
            ),
            harnx_script::ScriptStatus::Stopped => match &self.host_stop {
                Some(reason) => format!("script tool '{}' stopped: {reason}", self.name),
                None => format!(
                    "script tool '{}' stopped unexpectedly; this tool does not support host stops",
                    self.name
                ),
            },
            _ => format!(
                "script tool '{}' exited with code {}",
                self.name, self.result.exit_code
            ),
        }
    }

    /// The failure message: what went wrong plus bounded stderr (R7).
    fn message(&self) -> String {
        format!(
            "{}{}",
            self.status_message(),
            Self::stderr_suffix(&self.result.stderr)
        )
    }

    /// `"; stderr: …"` when the bounded stderr is non-empty, else nothing.
    // qual:allow(iosp) — one emptiness branch picks between two format calls; splitting the branch from the calls just renames the same two lines
    fn stderr_suffix(stderr: &str) -> String {
        let bounded = Self::bounded_stream(stderr);
        if bounded.trim().is_empty() {
            String::new()
        } else {
            format!("; stderr: {bounded}")
        }
    }

    /// Diagnostics for the error path. The engine attaches this as
    /// `partial_result` on the error result, so the exit status, streams,
    /// stream truncation flags and the inner-call trace stay visible to the
    /// model.
    fn failure_payload(&self) -> Value {
        let visible = self.visible_stdout();
        self.failure_payload_with(visible.as_deref(), &FailureLimits::default())
    }

    /// [`Self::failure_payload`] with each stream and the trace cut to
    /// `limits`, so the final serialized error can be fitted to the cap.
    /// `stdout` is what the model may see of it. `None` (`mcp` stdout that
    /// doesn't parse) still shows a short, uncut capture whole, as before
    /// filtering existed; a cut one would show an arbitrary slice of
    /// unfiltered content, so it is left out.
    pub(super) fn failure_payload_with(
        &self,
        stdout: Option<&str>,
        limits: &FailureLimits,
    ) -> Value {
        let bound =
            |text: &str, opts: &TruncateOpts| truncate_output(&sanitize_output_text(text), opts);
        let error = self.result.error.as_deref().or(self.host_stop.as_deref());
        let shown = self.trace.entries.len().min(limits.trace_rows);
        let stdout = match stdout {
            Some(stdout) => bound(stdout, &limits.stdout),
            None => self.unfiltered_stdout(&limits.stdout),
        };
        let mut payload = json!({
            "status": self.status(),
            "exit_code": self.result.exit_code,
            "stdout": stdout,
            "stderr": bound(&self.result.stderr, &limits.stderr),
            "stdout_truncated": self.result.stdout_truncated,
            "stderr_truncated": self.result.stderr_truncated,
            "limit_hit": self.result.limit_hit,
            "error": error.map(|error| bound(error, &limits.stderr)),
            "trace": Self::trace_json(&self.trace.entries[..shown]),
        });
        let dropped = self.trace.dropped + (self.trace.entries.len() - shown);
        if dropped > 0 {
            // Inner calls over the trace retention cap (or cut to fit the
            // result cap); their rows are gone, so the count is what's left.
            payload["trace_dropped"] = json!(dropped);
        }
        if let Some(failed_call) = self.failed_call() {
            payload["failed_call"] = failed_call;
        }
        payload
    }

    /// Trace rows in the same shape as the `bash` tool's payload.
    fn trace_json(entries: &[InnerTraceEntry]) -> Vec<Value> {
        entries
            .iter()
            .map(|entry| {
                json!({
                    "call_id": entry.call_id,
                    "name": entry.name,
                    "args_summary": entry.args_summary,
                    "status": entry.status.as_str(),
                    "bytes": entry.bytes,
                    "duration_ms": entry.duration_ms,
                })
            })
            .collect()
    }

    /// The first failed inner call: the run's retained `first_failed`, or the
    /// first non-Ok/non-Cancelled trace row when the run recorded none.
    fn failed_call(&self) -> Option<Value> {
        let entry = self.trace.first_failed.as_ref().or_else(|| {
            self.trace.entries.iter().find(|entry| {
                !matches!(
                    entry.status,
                    InnerTraceStatus::Ok | InnerTraceStatus::Cancelled
                )
            })
        })?;
        Some(json!({
            "name": entry.name,
            "args_summary": entry.args_summary,
            "status": entry.status.as_str(),
            "call_id": entry.call_id,
        }))
    }

    /// Abort is terminal for the whole batch, matching `BashProvider`;
    /// anything else is a normal recoverable tool error.
    fn error_result(&self, fatal: bool) -> ToolError {
        let error =
            error_with_partial_result(anyhow!("{}", self.message()), self.failure_payload());
        if fatal {
            ToolError::Fatal(error)
        } else {
            ToolError::Recoverable(error)
        }
    }

    /// R7 text result: stdout as the content text, with bounded stderr kept
    /// alongside (never failing the run) and a marker when the cap cut stdout.
    fn text_result(&self) -> ToolProviderOutput {
        ToolProviderOutput::new(self.text_payload())
    }

    fn text_payload(&self) -> Value {
        self.text_payload_with(
            self.displayed_stdout(),
            &Self::bounded_stream(&self.result.stderr),
        )
    }

    /// The text result with `text` as its content and `stderr` (already
    /// bounded) beside it.
    pub(super) fn text_payload_with(&self, text: String, stderr: &str) -> Value {
        let mut payload = json!({
            "status": "ok",
            "exit_code": self.result.exit_code,
            "limit_hit": self.result.limit_hit,
            "content": [{"type": "text", "text": text}],
        });
        if !stderr.trim().is_empty() {
            // Non-empty stderr with exit 0 is not a failure (R7), but it
            // would otherwise be invisible to the model.
            payload["stderr"] = json!(stderr);
        }
        if self.result.stdout_truncated {
            payload["stdout_truncated"] = json!(true);
        }
        payload
    }

    /// Sanitized stdout, carrying the truncation marker when the cap cut it
    /// (decision 7: keep the truncated text and say so).
    pub(super) fn displayed_stdout(&self) -> String {
        let mut stdout = sanitize_output_text(&self.result.stdout);
        if !self.result.stdout_truncated {
            return stdout;
        }
        if !stdout.is_empty() && !stdout.ends_with('\n') {
            stdout.push('\n');
        }
        stdout.push_str(STDOUT_TRUNCATION_MARKER);
        stdout
    }

    /// R7 JSON result: exactly one complete JSON value on stdout (decision 7);
    /// trailing content, empty output, multiple values, and output cut by
    /// the capture cap are errors. The truncation flag is checked before
    /// parsing: a cut stream can end right after a valid JSON value, and that
    /// value must not silently replace the complete output.
    fn parsed_stdout(&self) -> Result<Value, ToolError> {
        if self.result.stdout_truncated {
            return Err(self.invalid_output(format!(
                "printed past the stdout capture cap; {} output requires the complete value",
                self.output_name()
            )));
        }
        serde_json::from_str::<Value>(self.result.stdout.trim())
            .map_err(|error| self.invalid_output(format!("printed invalid JSON: {error}")))
    }

    fn output_name(&self) -> &'static str {
        match self.output {
            ScriptToolOutput::Text => "text",
            ScriptToolOutput::Json => "json",
            ScriptToolOutput::Mcp => "mcp",
        }
    }

    fn invalid_output(&self, problem: String) -> ToolError {
        ToolError::Recoverable(error_with_partial_result(
            anyhow!("script tool '{}' {problem}", self.name),
            self.failure_payload(),
        ))
    }

    /// The printed value is data, whatever keys it has. A script caller gets
    /// it as `structuredContent`, so its command prints it, applies the
    /// declared mapping, and Python gets an array or a number as that value.
    /// A string stays the result itself, so the command prints it as text.
    fn json_result(&self) -> Result<ToolProviderOutput, ToolError> {
        let value = self.parsed_stdout()?;
        if !self.structured_result || value.is_string() {
            return Ok(ToolProviderOutput::new(value));
        }
        Ok(ToolProviderOutput::new(json!({
            "content": [],
            "structuredContent": value,
        })))
    }

    /// An MCP tool result: `content` is for the model and `structuredContent`
    /// for script callers, so a direct call leaves the latter out.
    fn mcp_result(&self) -> Result<ToolProviderOutput, ToolError> {
        let mut value = self.parsed_stdout()?;
        if let Some(problem) = envelope_problem(&value) {
            return Err(self.invalid_output(format!("printed an invalid MCP result: {problem}")));
        }
        if !self.structured_result {
            if let Some(fields) = value.as_object_mut() {
                fields.remove("structuredContent");
            }
        }
        Ok(ToolProviderOutput::new(value))
    }

    /// Classify the run (R7) without the result cap; see
    /// `into_bounded_result` for what the model receives.
    pub(super) fn provider_result(&self) -> Result<ToolProviderOutput, ToolError> {
        if self.aborted {
            return Err(self.error_result(true));
        }
        if !self.succeeded() {
            return Err(self.error_result(false));
        }
        match self.output {
            ScriptToolOutput::Text => Ok(self.text_result()),
            ScriptToolOutput::Json => self.json_result(),
            ScriptToolOutput::Mcp => self.mcp_result(),
        }
    }
}

/// How much of each stream and of the trace a failure payload keeps.
pub(super) struct FailureLimits {
    pub(super) stdout: TruncateOpts,
    pub(super) stderr: TruncateOpts,
    pub(super) trace_rows: usize,
}

impl Default for FailureLimits {
    fn default() -> Self {
        Self {
            stdout: TruncateOpts::default(),
            stderr: TruncateOpts::default(),
            trace_rows: usize::MAX,
        }
    }
}

/// What makes `value` something other than an object with a `content` array
/// and, when present, a `structuredContent` object.
fn envelope_problem(value: &Value) -> Option<&'static str> {
    if !value.is_object() {
        return Some("expected an object with a content array");
    }
    if !value.get("content").is_some_and(Value::is_array) {
        return Some("content must be an array");
    }
    match value.get("structuredContent") {
        Some(structured) if !structured.is_object() => Some("structuredContent must be an object"),
        _ => None,
    }
}
