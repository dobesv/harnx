//! The result cap for script tools (D3 of #3128).
//!
//! A classified result whose final serialization fits
//! [`MAX_RESULT_BYTES`] passes unchanged. Otherwise stderr is trimmed first;
//! if the output still doesn't fit, the complete stdout is retained through
//! the run's `MediaStore` and the model gets a bounded preview with its
//! `cid:`. Failures stay failures: their diagnostics are cut to fit, and
//! `json` output the capture cap cut is retained and labelled partial.
//! `mcp` output is retained and previewed only as the model may see it,
//! without user-only content blocks; stdout that doesn't parse can't be
//! filtered, so it is never retained.

use anyhow::anyhow;
use harnx_core::partial_result::{error_with_partial_result, partial_result_of};
use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};
use harnx_core::script_tool::ScriptToolOutput;
use harnx_core::tool::{ToolError, ToolProviderOutput};
use harnx_core::tool_audience::without_user_only_blocks;
use harnx_structure::overflow::diagnostic_tail;
use harnx_toolset_server::result_limits::recovery_hint;
use serde_json::{json, Value};

use super::outcome::{FailureLimits, ScriptToolOutcome};
use crate::bash_inner::media::MediaStore;
use crate::retained_output::{serialized_len, OversizedSource, OversizedText, MAX_RESULT_BYTES};

const SUBJECT: &str = "Script tool output";
const STDERR_OMITTED: &str = "[stderr omitted to fit the result limit]";
/// Trace rows kept per shrink level of a failure payload.
const TRACE_ROWS: [usize; 4] = [usize::MAX, 100, 10, 0];
/// Stderr gets this fraction of the budget stdout gets at each shrink level,
/// and the first stderr level of an oversized success keeps this fraction of
/// the cap, so stderr always gives way before stdout.
const STDERR_DIVISOR: usize = 4;

fn opts(max_output_bytes: usize) -> TruncateOpts {
    TruncateOpts {
        max_output_bytes,
        ..TruncateOpts::default()
    }
}

/// Stderr variants for an oversized success, largest first.
fn stderr_levels(stderr: &str) -> [String; 3] {
    let sanitized = sanitize_output_text(stderr);
    let omitted = match sanitized.trim().is_empty() {
        true => String::new(),
        false => STDERR_OMITTED.to_owned(),
    };
    [
        truncate_output(&sanitized, &opts(MAX_RESULT_BYTES / STDERR_DIVISOR)),
        diagnostic_tail(&sanitized),
        omitted,
    ]
}

fn fits(value: &Value) -> bool {
    serialized_len(value) <= MAX_RESULT_BYTES
}

fn text_content(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

impl ScriptToolOutcome {
    /// What the model or calling script receives: [`Self::provider_result`]
    /// held to [`MAX_RESULT_BYTES`] of serialized output.
    pub(super) async fn into_bounded_result(
        self,
        store: Option<&dyn MediaStore>,
    ) -> Result<ToolProviderOutput, ToolError> {
        match self.provider_result() {
            Ok(output) if fits(&output.value) => Ok(output),
            Ok(output) => Ok(ToolProviderOutput::new(
                self.bounded_success(&output.value, store).await,
            )),
            Err(error) => Err(self.bounded_failure(error, store).await),
        }
    }

    async fn bounded_success(&self, value: &Value, store: Option<&dyn MediaStore>) -> Value {
        match self.output {
            ScriptToolOutput::Text => self.bounded_text_success(store).await,
            // Printed JSON is data: a top-level `isError` in it means nothing.
            ScriptToolOutput::Json => {
                Self::bounded_envelope(&self.retain_stdout(store).await, false).await
            }
            ScriptToolOutput::Mcp => self.bounded_mcp_success(value, store).await,
        }
    }

    /// An MCP envelope is previewed and retained as the model would see it:
    /// `value` already lacks `structuredContent` unless a script asked for
    /// it, and user-only content blocks are left out here, since both the
    /// preview and the retained `cid:` reach the model.
    /// When leaving those blocks out is enough to fit, the filtered result
    /// is returned as it is.
    async fn bounded_mcp_success(&self, value: &Value, store: Option<&dyn MediaStore>) -> Value {
        match visible_mcp(value) {
            Ok(fitting) => fitting,
            Err(visible) => self.retain_mcp(&visible, mcp_is_error(value), store).await,
        }
    }

    async fn retain_mcp(
        &self,
        visible: &str,
        is_error: bool,
        store: Option<&dyn MediaStore>,
    ) -> Value {
        let source = OversizedSource {
            text: visible,
            ..self.success_source()
        };
        let retained = OversizedText::retain(store, source).await;
        Self::bounded_envelope(&retained, is_error).await
    }

    /// Text output: trimming stderr may be enough; otherwise retain stdout.
    async fn bounded_text_success(&self, store: Option<&dyn MediaStore>) -> Value {
        match self.text_with_trimmed_stderr() {
            Some(value) => value,
            None => self.bounded_text(&self.retain_stdout(store).await).await,
        }
    }

    async fn retain_stdout(&self, store: Option<&dyn MediaStore>) -> OversizedText {
        OversizedText::retain(store, self.success_source()).await
    }

    /// Text whose stdout fits once stderr is trimmed needs no retention.
    fn text_with_trimmed_stderr(&self) -> Option<Value> {
        stderr_levels(&self.result.stderr)
            .iter()
            .map(|stderr| self.text_payload_with(self.displayed_stdout(), stderr))
            .find(fits)
    }

    fn success_source(&self) -> OversizedSource<'_> {
        let mime = match self.output {
            ScriptToolOutput::Text => None,
            _ => Some("application/json"),
        };
        let label = self.result.stdout_truncated.then(|| {
            format!(
                "[stdout truncated at the script output cap: the original holds only the {} captured bytes; discarded output is unavailable.]",
                self.result.stdout.len()
            )
        });
        OversizedSource {
            subject: SUBJECT,
            text: &self.result.stdout,
            mime,
            label,
        }
    }

    /// The text result with a preview for content and stderr shed first.
    async fn bounded_text(&self, retained: &OversizedText) -> Value {
        for stderr in stderr_levels(&self.result.stderr) {
            let base = self.text_payload_with(String::new(), &stderr);
            let wrap = move |text: String| {
                let mut value = base.clone();
                value["content"][0]["text"] = json!(text);
                value
            };
            if let Some(value) = retained.fit(MAX_RESULT_BYTES, wrap).await {
                return value;
            }
        }
        self.text_payload_with(SUBJECT.to_owned() + " exceeded the result limit.", "")
    }

    /// `json`/`mcp` output as a text preview: no `structuredContent`, so a
    /// calling script never mistakes the preview for the data. `is_error`
    /// carries an MCP envelope's `isError`.
    async fn bounded_envelope(retained: &OversizedText, is_error: bool) -> Value {
        let wrap = move |text: String| {
            let mut value = text_content(text);
            if is_error {
                value["isError"] = json!(true);
            }
            value
        };
        let fallback = wrap(SUBJECT.to_owned() + " exceeded the result limit.");
        retained
            .fit(MAX_RESULT_BYTES, wrap)
            .await
            .unwrap_or(fallback)
    }

    /// The same error with its message and partial result cut to fit.
    /// `json` stdout the capture cap cut is retained (labelled partial) even
    /// when the error already fits, since its bytes are otherwise lost.
    /// `mcp` stdout is retained only as the model may see it (see
    /// [`ScriptToolOutcome::visible_stdout`]); stdout that doesn't parse,
    /// cut or not, is never retained.
    async fn bounded_failure(&self, error: ToolError, store: Option<&dyn MediaStore>) -> ToolError {
        let (fatal, error) = match error {
            ToolError::Fatal(error) => (true, error),
            ToolError::Recoverable(error) => (false, error),
        };
        let invalid_output = self.succeeded() && self.output != ScriptToolOutput::Text;
        let visible = self.visible_stdout();
        let partial_capture = invalid_output && visible.is_some() && self.result.stdout_truncated;
        let message = format!("{error:#}");
        let original = json!({
            "is_error": true,
            "error": message,
            "partial_result": partial_result_of(&error),
        });
        if !partial_capture && fits(&original) {
            return rewrap(fatal, error);
        }
        let mut message = match invalid_output {
            true => message,
            false => self.compact_message(),
        };
        let mut stdout_url = None;
        match (invalid_output, visible.as_deref()) {
            (true, Some(text)) => {
                let retained = OversizedText::retain(store, failure_source(text)).await;
                message.push_str(&self.stdout_notice(text.len(), &retained));
                stdout_url = retained.url().map(str::to_owned);
            }
            (true, None) => message.push_str(&self.unfiltered_stdout_notice()),
            (false, _) => {}
        }
        let payload =
            self.fitted_failure_payload(&message, visible.as_deref(), stdout_url.as_deref());
        rewrap(
            fatal,
            error_with_partial_result(anyhow!("{message}"), payload),
        )
    }

    /// Status plus the tail of stderr, instead of the bounded-stream suffix.
    fn compact_message(&self) -> String {
        let tail = diagnostic_tail(&sanitize_output_text(&self.result.stderr));
        match tail.trim().is_empty() {
            true => self.status_message(),
            false => format!("{}; stderr tail: {tail}", self.status_message()),
        }
    }

    fn stdout_notice(&self, size: usize, retained: &OversizedText) -> String {
        let kind = match self.result.stdout_truncated {
            true => "partial: the capture cap cut it, so this is not the complete output",
            false => "complete",
        };
        match retained.url() {
            Some(url) => format!(
                "; captured stdout ({size} bytes, {kind}) retained at {url}. {}",
                recovery_hint(url, retained.mime())
            ),
            None => format!("; captured stdout ({size} bytes, {kind}) was not retained"),
        }
    }

    fn unfiltered_stdout_notice(&self) -> String {
        format!(
            "; captured stdout ({} bytes) was not retained: it is not a complete JSON value, so content addressed only to the user can't be removed from it",
            self.result.stdout.len()
        )
    }

    /// The failure payload with streams and trace shrunk (stderr fastest)
    /// until the whole error fits the cap. `stdout` is what the model may
    /// see of it, as for [`ScriptToolOutcome::failure_payload_with`].
    fn fitted_failure_payload(
        &self,
        message: &str,
        stdout: Option<&str>,
        stdout_url: Option<&str>,
    ) -> Value {
        let candidates = TRACE_ROWS.iter().enumerate().map(|(level, &trace_rows)| {
            let share = MAX_RESULT_BYTES >> (2 + 2 * level);
            FailureLimits {
                stdout: opts(share),
                stderr: opts(share / STDERR_DIVISOR),
                trace_rows,
            }
        });
        let mut payload = Value::Null;
        for limits in candidates {
            payload = self.failure_payload_with(stdout, &limits);
            if let Some(url) = stdout_url {
                payload["stdout_original"] = json!(url);
                payload["stdout_original_partial"] = json!(self.result.stdout_truncated);
            }
            let whole = json!({"is_error": true, "error": message, "partial_result": payload});
            if fits(&whole) {
                return payload;
            }
        }
        payload
    }
}

fn failure_source(text: &str) -> OversizedSource<'_> {
    OversizedSource {
        subject: "Script tool stdout",
        text,
        mime: None,
        label: None,
    }
}

fn rewrap(fatal: bool, error: anyhow::Error) -> ToolError {
    match fatal {
        true => ToolError::Fatal(error),
        false => ToolError::Recoverable(error),
    }
}

/// Whether an MCP envelope reports a failure.
fn mcp_is_error(value: &Value) -> bool {
    value.get("isError") == Some(&Value::Bool(true))
}

#[cfg(test)]
mod tests;

/// The model's view of an MCP envelope: the value itself when it fits once
/// user-only blocks are gone, else its serialized text to retain.
fn visible_mcp(value: &Value) -> Result<Value, String> {
    let filtered = without_user_only_blocks(value);
    match fits(&filtered) {
        true => Ok(filtered.into_owned()),
        false => Err(filtered.to_string()),
    }
}
