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
        if params.grep.is_some() && std::str::from_utf8(bytes).is_err() {
            return tool_error(
                "on_overflow=error cannot return complete text: file is not valid UTF-8",
            );
        }
        // Preserve existing valid-source formatting. Malformed sources keep raw
        // LF/CRLF boundaries until positional membership is known.
        let text = std::str::from_utf8(bytes)
            .ok()
            .map(|_| Self::decode_file(bytes, style));
        let all_lines = strict_source_rows(bytes, text.as_deref(), style);
        // Compile even for an empty source; invalid grep is never empty success.
        let lines = strict_matching_lines(&all_lines, params.grep.as_deref())?;
        if all_lines.is_empty() {
            let message = format!("{} (empty file, 0 lines)", params.path);
            return Ok(Self::nothing_to_read(&params.path, message, style));
        }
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
        let decoded = decode_rows(&lines, style);
        let Ok(decoded) = decoded else {
            return tool_error("on_overflow=error cannot return complete text: file is not valid UTF-8 in selected rows");
        };
        let lines: Vec<_> = decoded
            .iter()
            .map(|(number, row)| (*number, row.as_str()))
            .collect();
        let terminated = text
            .as_deref()
            .map_or_else(|| bytes.ends_with(b"\n"), |text| text.ends_with('\n'));
        strict_selection_result(
            selected_params,
            style,
            ReadSelection {
                start_line: lines.first().map_or(0, |(number, _)| *number),
                end_line: lines.last().map_or(0, |(number, _)| *number),
                lines,
                total_lines: total,
                file_bytes: bytes.len(),
                notes,
                unterminated_line: (!terminated).then_some(total),
            },
        )
    }

    pub(super) fn strict_image_result(
        mut result: CallToolResult,
        params: &ReadFileParams,
    ) -> CallToolResult {
        if params.on_overflow != Some(harnx_structure::overflow::OverflowMode::Error) {
            return result;
        }
        let cap = params
            .max_output_bytes
            .unwrap_or(TruncateOpts::default().max_output_bytes);
        let failure = CallToolResult::error(vec![ContentBlock::text(
            harnx_structure::overflow::error_message(
                params.max_output_bytes,
                cap,
                "selected image response exceeds byte budget",
            ),
        )]);
        if serde_json::to_vec(&result).map_or(true, |bytes| bytes.len() > cap) {
            return failure;
        }
        if crate::toolset::NATIVE_DISPATCH.try_with(|_| ()).is_ok() {
            harnx_toolset_server::delivery_budget::defer(&mut result, cap, failure);
        }
        result
    }
}

fn selected_size(
    lines: &[(usize, &str)],
    params: &ReadFileParams,
    style: ResultStyle,
    terminated: bool,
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
                .filter(|(n, _)| terminated || *n != total)
                .count(),
        }
}

fn strict_matching_lines<'a>(
    lines: &[&'a [u8]],
    grep: Option<&str>,
) -> Result<Vec<(usize, &'a [u8])>, ErrorData> {
    let regex = grep
        .map(Regex::new)
        .transpose()
        .map_err(|e| invalid_params(format!("invalid grep regex: {e}")))?;
    let mut selected = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let matches = regex.as_ref().map_or(Ok(true), |regex| {
            // Grep sources were validated in full, before selection or decoding.
            let line = std::str::from_utf8(line)
                .map_err(|e| invalid_params(format!("file is not valid UTF-8: {e}")))?;
            regex
                .is_match(line)
                .map_err(|e| invalid_params(format!("grep evaluation failed: {e}")))
        })?;
        if matches {
            selected.push((i + 1, *line));
        }
    }
    Ok(selected)
}

fn strict_source_rows<'a>(
    bytes: &'a [u8],
    text: Option<&'a str>,
    style: ResultStyle,
) -> Vec<&'a [u8]> {
    if let Some(text) = text {
        return FsServer::split_file_lines(text, style)
            .into_iter()
            .map(str::as_bytes)
            .collect();
    }
    bytes
        .split_inclusive(|&byte| byte == b'\n')
        .filter(|row| !row.is_empty())
        .map(|row| {
            let Some(row) = row.strip_suffix(b"\n") else {
                return row;
            };
            if style == ResultStyle::Model {
                row.strip_suffix(b"\r").unwrap_or(row)
            } else {
                row
            }
        })
        .collect()
}

fn decode_rows(
    lines: &[(usize, &[u8])],
    style: ResultStyle,
) -> Result<Vec<(usize, String)>, std::str::Utf8Error> {
    lines
        .iter()
        .map(|(number, row)| {
            std::str::from_utf8(row).map(|_| (*number, FsServer::decode_file(row, style)))
        })
        .collect()
}

fn strict_selection_result(
    mut params: ReadFileParams,
    style: ResultStyle,
    selection: ReadSelection<'_>,
) -> Result<CallToolResult, ErrorData> {
    let required = selected_size(
        &selection.lines,
        &params,
        style,
        selection.unterminated_line.is_none(),
        selection.total_lines,
    );
    let cap = params
        .max_output_bytes
        .unwrap_or(TruncateOpts::default().max_output_bytes);
    if required > cap {
        return tool_error(harnx_structure::overflow::error_message(
            params.max_output_bytes,
            cap,
            &format!("selected file content requires {required} bytes"),
        ));
    }
    params.head_lines = Some(usize::MAX);
    params.tail_lines = Some(0);
    if style == ResultStyle::Script {
        return Ok(script_read_result(&params, selection));
    }
    render_read_result(
        &params,
        selection.lines,
        selection.total_lines,
        selection.start_line,
        selection.end_line,
        selection.file_bytes,
        selection.notes,
    )
}
