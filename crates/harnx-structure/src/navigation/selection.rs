// qual:allow(srp, max_independent_clusters=3) reason: "Keep source matching, source-window budgeting and continuation rendering together; each serves the same structural selection API."
use super::{
    entry_row, internal_error, invalid_params, page, tool_error, NavigationError,
    NavigationOptions, NavigationPage, OUTPUT_CAP,
};
use crate::{Entry, Index};
use harnx_core::safety::DEFAULT_MAX_LINES;
use serde_json::json;
const CANDIDATE_LIMIT: usize = 20;

pub(super) fn read(
    source: &str,
    index: &Index,
    selector: &str,
    params: &NavigationOptions,
) -> Result<NavigationPage, NavigationError> {
    let matches = match index.matches(selector) {
        Ok(matches) => matches,
        Err(message) => return tool_error(message),
    };
    if matches.is_empty() {
        return match crate::data_resolve::resolve(source, index, selector) {
            Ok(Some(entry)) => read_entry(source, &entry, params),
            Ok(None) => tool_error(
                "No section, symbol or data path matches select. Request view=outline to discover candidates.",
            ),
            Err(message) => tool_error(message),
        };
    }
    if matches.len() > 1 {
        return ambiguous(&matches);
    }
    if !index.complete {
        return tool_error("Selection requires a complete syntax index. Request view=outline for parsing notes, or use an ordinary content read.");
    }
    read_entry(source, matches[0], params)
}

fn read_entry(
    source: &str,
    entry: &Entry,
    params: &NavigationOptions,
) -> Result<NavigationPage, NavigationError> {
    let selected = source
        .get(entry.start_byte..entry.end_byte)
        .ok_or_else(|| {
            internal_error("Entry byte range is invalid for the provided source".into())
        })?;
    let start = selection_start(selected, params)?;
    let total_lines = source.lines().count();
    let start_line = entry.start_line + selected[..start].bytes().filter(|&b| b == b'\n').count();
    let end = selection_end(selected, start, start_line, total_lines, params)?;
    let text = render_source(
        &selected[start..end],
        start_line,
        params.line_numbers == Some(true),
    );
    let end_line = start_line + selected[start..end].bytes().filter(|&b| b == b'\n').count()
        - usize::from(selected[start..end].ends_with('\n'));
    let next_byte = (end < selected.len()).then_some(end);
    let mut notes = Vec::new();
    if let Some(next) = next_byte {
        notes.push(format!("Selection truncated; continue with select={}, byte_offset={next} (bytes within selected source, omit offset)", entry.id));
    }
    let fields = json!({
        "text": text, "notes": notes,
        "total_lines": total_lines, "start_line": start_line, "end_line": end_line,
        "selected_id": entry.id, "next_byte_offset": next_byte, "complete": next_byte.is_none(),
    });
    Ok(page(
        fields,
        format!(
            "Read {} [{}:{}] in {}",
            entry.qualified, start_line, end_line, params.source_name
        ),
    ))
}

fn ambiguous(matches: &[&Entry]) -> Result<NavigationPage, NavigationError> {
    let mut message = format!(
        "Ambiguous select: {} candidates. Select an ID or qualified path.\n",
        matches.len()
    );
    for entry in matches.iter().take(CANDIDATE_LIMIT) {
        message.push_str(&entry_row(entry));
    }
    if matches.len() > CANDIDATE_LIMIT {
        message.push_str("More candidates omitted; page view=outline to see all.\n");
    }
    tool_error(harnx_core::safety::sanitize_output_text(&message))
}

fn selection_start(selected: &str, params: &NavigationOptions) -> Result<usize, NavigationError> {
    if let Some(byte) = params.byte_offset {
        if byte >= selected.len() || !selected.is_char_boundary(byte) {
            return Err(invalid_params(
                "byte_offset must be a UTF-8 boundary within selected source",
            ));
        }
        return Ok(byte);
    }
    let offset = params.offset.unwrap_or(1);
    if offset == 1 {
        return Ok(0);
    }
    selected
        .match_indices('\n')
        .nth(offset - 2)
        .map(|(i, _)| i + 1)
        .filter(|&i| i < selected.len())
        .ok_or_else(|| {
            invalid_params("offset is beyond the selected source (offset is relative to selection)")
        })
}

fn render_source(source: &str, start_line: usize, numbered: bool) -> String {
    if !numbered {
        return source.to_string();
    }
    source
        .split_inclusive('\n')
        .enumerate()
        .map(|(i, line)| format!("{}: {line}", start_line + i))
        .collect()
}

fn fit_source(selected: &str, start: usize, line_end: usize, cap: usize, prefix: usize) -> usize {
    let mut end = start;
    let mut size = 0;
    let mut line_start = true;
    // Prefix overhead is bounded by the decimal width of any source line.
    for ch in selected[start..line_end].chars() {
        let cost = ch.len_utf8() + if line_start { prefix } else { 0 };
        if size + cost > cap {
            break;
        }
        size += cost;
        end += ch.len_utf8();
        line_start = ch == '\n';
    }
    end
}

fn selection_end(
    selected: &str,
    start: usize,
    start_line: usize,
    total_lines: usize,
    params: &NavigationOptions,
) -> Result<usize, NavigationError> {
    let limit = params
        .limit
        .unwrap_or(DEFAULT_MAX_LINES)
        .min(DEFAULT_MAX_LINES);
    let line_end = selected[start..]
        .match_indices('\n')
        .nth(limit - 1)
        .map_or(selected.len(), |(i, _)| start + i + 1);
    let cap = params
        .max_output_bytes
        .unwrap_or(OUTPUT_CAP)
        .min(OUTPUT_CAP);
    let prefix = if params.line_numbers == Some(true) {
        total_lines.to_string().len() + 2
    } else {
        0
    };
    let strict = params.on_overflow == Some(crate::overflow::OverflowMode::Error);
    let end = if strict {
        let required = render_source(
            &selected[start..line_end],
            start_line,
            params.line_numbers == Some(true),
        )
        .len();
        if required > cap {
            start
        } else {
            line_end
        }
    } else {
        fit_source(selected, start, line_end, cap, prefix)
    };
    if strict {
        let requested_end = params.limit.map_or(selected.len(), |limit| {
            selected[start..]
                .match_indices('\n')
                .nth(limit - 1)
                .map_or(selected.len(), |(i, _)| start + i + 1)
        });
        if end < requested_end {
            return Err(NavigationError::Content(crate::overflow::error_message(
                params.max_output_bytes,
                cap,
                "selected source exceeds byte budget or structural line safety limit",
            )));
        }
    }
    if end == start && start < selected.len() {
        return Err(NavigationError::Content(
            "max_output_bytes is too small for the next character/line prefix; increase it".into(),
        ));
    }
    Ok(end)
}
