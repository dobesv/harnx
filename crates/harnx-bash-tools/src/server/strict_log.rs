//! Complete-or-error retained-log selections.
use super::log_read::offset_error;
use super::script_log::log_line;
use super::{tool_error, BashServer, ReadExecLogParams};
use harnx_core::safety::sanitize_output_text;
use harnx_core::safety::TruncateOpts;
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData, Role};
use std::path::PathBuf;

impl BashServer {
    // qual:allow(iosp) — Validate the selected log window before rendering either native or script output; no partial result escapes this boundary.
    pub(super) fn strict_log_result(
        path: PathBuf,
        content: String,
        mut params: ReadExecLogParams,
        script: bool,
    ) -> Result<CallToolResult, ErrorData> {
        let content = if script {
            content
        } else {
            sanitize_output_text(&content)
        };
        let loaded = Self::filter_log_lines(path, &content, &params)?;
        if !loaded.notices.is_empty() {
            return tool_error("Cannot certify complete log selection: grep evaluation failed");
        }
        let total = loaded.lines.len();
        if let Some(message) = offset_error(&loaded.path, params.offset, total) {
            return tool_error(message);
        }
        params.limit.get_or_insert(usize::MAX);
        let (mut lines, mut notes) = Self::select_checked_log_lines(loaded.lines, &params)?;
        if params.head_lines.is_some() || params.tail_lines.is_some() {
            let head = params.head_lines.unwrap_or(0);
            let tail = params.tail_lines.unwrap_or(0);
            if head.saturating_add(tail) < lines.len() {
                notes.push(format!("{} lines left out", lines.len() - head - tail));
                lines.drain(head..lines.len() - tail);
            }
        }
        let rows = lines
            .iter()
            .map(|(n, l)| log_line(*n, l, params.line_numbers.unwrap_or(!script)));
        // Each script row needs its terminator, including empty final rows.
        let text = if script {
            rows.map(|row| format!("{row}\n")).collect::<String>()
        } else {
            rows.collect::<Vec<_>>().join("\n")
        };
        let cap = params
            .max_output_bytes
            .unwrap_or(TruncateOpts::default().max_output_bytes);
        if text.len() > cap {
            return tool_error(harnx_structure::overflow::error_message(
                params.max_output_bytes,
                cap,
                "requested retained-log window exceeds byte budget",
            ));
        }
        let summary = format!(
            "Read {}/{} ({total} lines)",
            params.execution_id, params.stream
        );
        if script {
            return Ok(super::script_pending::structured(
                serde_json::json!({
                    "execution_id": params.execution_id, "stream": params.stream, "text": text,
                    "notes": notes, "total_lines": total,
                    "start_line": lines.first().map(|(n,_)| n), "end_line": lines.last().map(|(n,_)| n),
                }),
                summary,
            ));
        }
        Ok(CallToolResult::success(vec![
            ContentBlock::text(text).with_audience(vec![Role::Assistant]),
            ContentBlock::text(summary).with_audience(vec![Role::User]),
        ]))
    }
}
