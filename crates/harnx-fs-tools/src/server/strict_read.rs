//! Complete-or-error content checks after intentional selection.
use super::{invalid_params, tool_error, FsServer, ReadFileParams, ResultStyle};
use crate::script_result::{script_read_result, ReadSelection};
use crate::summary::render_read_result;
use fancy_regex::Regex;
use harnx_core::safety::TruncateOpts;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData};

impl FsServer {
    // qual:allow(iosp) — Select and size content before dispatching to the existing model/script renderers.
    pub(super) fn strict_read_result(
        bytes: &[u8],
        params: &ReadFileParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        if std::str::from_utf8(bytes).is_err() {
            return tool_error(
                "on_overflow=error cannot return complete text: file is not valid UTF-8",
            );
        }
        let text = Self::decode_file(bytes, style);
        let all_lines = Self::split_file_lines(&text, style);
        if all_lines.is_empty() {
            let message = format!("{} (empty file, 0 lines)", params.path);
            return Ok(Self::nothing_to_read(&params.path, message, style));
        }
        let lines = strict_matching_lines(&all_lines, params.grep.as_deref())?;
        if lines.is_empty() {
            return Ok(Self::nothing_to_read(
                &params.path,
                "No matching lines found".into(),
                style,
            ));
        }
        let mut selected_params = params.clone();
        selected_params.limit = Some(params.limit.unwrap_or(usize::MAX));
        let mut notes = Vec::new();
        let total = all_lines.len();
        let (mut lines, _, _) = Self::paginate_read_lines(&selected_params, lines, &mut notes)?;
        let omitted = crate::script_result::apply_head_tail(&mut lines, params);
        if omitted > 0 {
            notes.push(format!("{omitted} lines left out"));
        }
        let start = lines.first().map_or(0, |(number, _)| *number);
        let end = lines.last().map_or(0, |(number, _)| *number);
        let required = selected_size(&lines, params, style, &text, all_lines.len());
        let cap = params
            .max_output_bytes
            .unwrap_or(harnx_core::safety::TruncateOpts::default().max_output_bytes);
        if required > cap {
            return tool_error(harnx_structure::overflow::error_message(
                params.max_output_bytes,
                cap,
                &format!("selected file content requires {required} bytes"),
            ));
        }
        selected_params.head_lines = Some(usize::MAX);
        selected_params.tail_lines = Some(0);
        if style == ResultStyle::Script {
            return Ok(script_read_result(
                &selected_params,
                ReadSelection {
                    lines,
                    total_lines: total,
                    start_line: start,
                    end_line: end,
                    file_bytes: bytes.len(),
                    notes,
                    unterminated_line: (!text.ends_with('\n')).then_some(all_lines.len()),
                },
            ));
        }
        render_read_result(
            &selected_params,
            lines,
            total,
            start,
            end,
            bytes.len(),
            notes,
        )
    }

    pub(super) fn strict_image_result(
        result: CallToolResult,
        params: &ReadFileParams,
    ) -> CallToolResult {
        if params.on_overflow != Some(harnx_structure::overflow::OverflowMode::Error) {
            return result;
        }
        let cap = params
            .max_output_bytes
            .unwrap_or(TruncateOpts::default().max_output_bytes);
        if serde_json::to_vec(&result).map_or(true, |bytes| bytes.len() > cap) {
            return CallToolResult::error(vec![ContentBlock::text(
                harnx_structure::overflow::error_message(
                    params.max_output_bytes,
                    cap,
                    "selected image response exceeds byte budget",
                ),
            )]);
        }
        result
    }
}

fn selected_size(
    lines: &[(usize, &str)],
    params: &ReadFileParams,
    style: ResultStyle,
    text: &str,
    total: usize,
) -> usize {
    lines
        .iter()
        .map(|(n, line)| {
            line.len()
                + if match style {
                    ResultStyle::Model => params.line_numbers != Some(false),
                    ResultStyle::Script => params.line_numbers == Some(true),
                } {
                    n.to_string().len() + 2
                } else {
                    0
                }
        })
        .sum::<usize>()
        + match style {
            ResultStyle::Model => lines.len().saturating_sub(1),
            ResultStyle::Script => lines
                .iter()
                .filter(|(n, _)| text.ends_with('\n') || *n != total)
                .count(),
        }
}

fn strict_matching_lines<'a>(
    lines: &[&'a str],
    grep: Option<&str>,
) -> Result<Vec<(usize, &'a str)>, ErrorData> {
    let regex = grep
        .map(Regex::new)
        .transpose()
        .map_err(|e| invalid_params(format!("invalid grep regex: {e}")))?;
    let mut selected = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let matches = regex
            .as_ref()
            .map_or(Ok(true), |regex| regex.is_match(line))
            .map_err(|e| invalid_params(format!("grep evaluation failed: {e}")))?;
        if matches {
            selected.push((i + 1, *line));
        }
    }
    Ok(selected)
}
