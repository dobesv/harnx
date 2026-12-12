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
        content: Vec<u8>,
        mut params: ReadExecLogParams,
        script: bool,
    ) -> Result<CallToolResult, ErrorData> {
        let loaded = strict_rows(path, &content, &params, script)?;
        if !loaded.notices.is_empty() {
            return tool_error("Cannot certify complete log selection: grep evaluation failed");
        }
        let path = loaded.path;
        let rows = loaded.lines;
        let total = rows.len();
        if let Some(message) = offset_error(&path, params.offset, total) {
            return tool_error(message);
        }
        params.limit.get_or_insert(usize::MAX);
        let (mut lines, mut notes) = Self::select_checked_log_lines(rows, &params)?;
        if params.head_lines.is_some() || params.tail_lines.is_some() {
            let head = params.head_lines.unwrap_or(0);
            let tail = params.tail_lines.unwrap_or(0);
            if head.saturating_add(tail) < lines.len() {
                notes.push(format!("{} lines left out", lines.len() - head - tail));
                lines.drain(head..lines.len() - tail);
            }
        }
        let lines = lines
            .into_iter()
            .map(|(number, bytes)| {
                let row =
                    std::str::from_utf8(&bytes).map_err(|error| invalid_text(&path, error))?;
                Ok((
                    number,
                    if script {
                        row.to_owned()
                    } else {
                        sanitize_output_text(row)
                    },
                ))
            })
            .collect::<Result<Vec<_>, ErrorData>>()?;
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

/// Grep membership needs a valid entire source; positional selection can keep
/// raw rows until the final window is known. LF and CRLF match `str::lines`.
fn strict_rows(
    path: PathBuf,
    content: &[u8],
    params: &ReadExecLogParams,
    script: bool,
) -> Result<super::log_read::LoadedLog<Vec<u8>>, ErrorData> {
    let (lines, notices) = if params.grep.is_some() || std::str::from_utf8(content).is_ok() {
        let text = std::str::from_utf8(content).map_err(|error| invalid_text(&path, error))?;
        let text = if script {
            text.to_owned()
        } else {
            sanitize_output_text(text)
        };
        let loaded = BashServer::filter_log_lines(path.clone(), &text, params)?;
        (
            loaded
                .lines
                .into_iter()
                .map(|(n, row)| (n, row.into_bytes()))
                .collect(),
            loaded.notices,
        )
    } else {
        let lines = super::text_integrity::byte_rows(content)
            .enumerate()
            .map(|(index, row)| {
                let row = row
                    .strip_suffix(b"\n")
                    .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
                    .unwrap_or(row);
                (index + 1, row.to_vec())
            })
            .collect();
        (lines, Vec::new())
    };
    Ok(super::log_read::LoadedLog {
        path,
        lines,
        notices,
    })
}

fn invalid_text(path: &std::path::Path, error: std::str::Utf8Error) -> ErrorData {
    super::internal_error(format!(
        "cannot read complete retained log '{}': selected text contains invalid UTF-8: {error}",
        path.display()
    ))
}
