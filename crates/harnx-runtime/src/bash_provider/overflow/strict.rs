use super::super::{json, BashOutcome, Value};
use harnx_core::safety::sanitize_output_text;
use harnx_structure::overflow;

impl BashOutcome {
    pub(super) fn prepare_strict(&mut self) {
        let sources = [&self.stdout, &self.stderr];
        let captured = self.strict_capture_complete(&sources);
        // `ScriptRun` carries typed capture-truncation flags without a decode-loss
        // provenance flag, so valid literal U+FFFD is allowed as text and
        // `sanitize_output_text` stays presentation-only (byte-identical encoding of
        // stripped control/replacement characters is not promised).
        let selected = sources.map(|source| {
            overflow::line_window(
                &sanitize_output_text(source),
                self.params.head_lines,
                self.params.tail_lines,
            )
        });
        let payload = self.payload_with_streams(Some(&selected[0]), Some(&selected[1]), [true; 2]);
        let budget = self.truncate_opts().max_output_bytes;
        if captured && serde_json::to_vec(&payload).is_ok_and(|bytes| bytes.len() <= budget) {
            self.prepared_payload = Some(payload);
            return;
        }
        let reason = strict_failure_reason(captured);
        let message = self.strict_error_message(budget, reason);
        self.images.discard_resolution();
        self.prepared_payload = Some(self.strict_error_payload(&message));
        self.overflow_error = Some(message);
    }

    fn strict_capture_complete(&self, sources: &[&String; 2]) -> bool {
        let head_requested = self.params.head_lines.unwrap_or(0);
        let has_line_window = self.params.head_lines.is_some() || self.params.tail_lines.is_some();
        let tail_zero = self.params.tail_lines.unwrap_or(0) == 0;
        sources
            .iter()
            .zip([self.stdout_truncated, self.stderr_truncated])
            .all(|(source, cut)| {
                !cut || (has_line_window
                    && tail_zero
                    && source.matches('\n').count() >= head_requested)
            })
    }

    fn strict_error_message(&self, budget: usize, reason: &str) -> String {
        let execution_note = if self.status == "ok" && self.exit_code == 0 {
            "output delivery failed, not execution."
        } else {
            "output delivery failed independently of script execution status."
        };
        let error_tail = overflow::diagnostic_tail(self.error.as_deref().unwrap_or_default());
        let error_suffix = if error_tail.is_empty() {
            String::new()
        } else {
            format!(" {error_tail}")
        };
        format!(
            "{} Script already ran (status={}, exit_code={}); {execution_note} Do not blindly rerun side effects. Bash has no retained execution log; reduce output in-script or select completely captured head lines.{error_suffix}",
            overflow::error_message(self.params.max_output_bytes, budget, reason),
            self.status,
            self.exit_code,
        )
    }

    fn strict_error_payload(&self, message: &str) -> Value {
        let mut payload = json!({
            "status": self.status,
            "exit_code": self.exit_code,
            "stdout_truncated": self.stdout_truncated || !self.stdout.is_empty(),
            "stderr_truncated": self.stderr_truncated || !self.stderr.is_empty(),
            "stdout_capture_truncated": self.stdout_truncated,
            "stderr_capture_truncated": self.stderr_truncated,
            "capture_limited": self.limit_hit.is_some() || self.stdout_truncated || self.stderr_truncated,
            "details_omitted": true,
            "content": [{"type": "text", "text": message}],
        });
        if let Some(failed_call) = self.failed_call() {
            payload["failed_call"] = failed_call;
        }
        payload
    }
}

fn strict_failure_reason(captured: bool) -> &'static str {
    if captured {
        "complete serialized Bash report exceeds byte budget"
    } else {
        "backend capture discarded output needed by the requested selection; discarded bytes are unavailable"
    }
}
