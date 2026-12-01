//! Chronological discovery uses the ordinary reader's filters and scan bounds.
use super::{
    history_entry_id, json, NavigationContext, ReadMode, ReadOptions, SessionLogEntry, Value,
};
use crate::nats_worker::session_read::{entry_matches, EventWindow, SequentialRead};
use harnx_core::message::{MessageContent, MessageContentPart};

const TOOL_LABEL_LIMIT: usize = 8;
const POINTER_LIMIT: usize = 8;
const RESULT_POINTER_LIMIT: usize = 4;
const TEXT_POINTER_LIMIT: usize = 2;
const CALL_ID_LABEL_BYTES: usize = 96;
const LABEL_CHARS: usize = 160;

pub(super) fn page(
    entries: &[(u64, SessionLogEntry)],
    capped: bool,
    scanned: Option<u64>,
    read: &SequentialRead,
    context: &NavigationContext<'_>,
) -> Result<Value, String> {
    let window = EventWindow {
        entries,
        capped,
        scanned_through: scanned,
    }
    .bounded(read);
    let matches: Vec<_> = window
        .entries
        .iter()
        .filter(|(index, entry)| entry_matches(read, *index, entry))
        .collect();
    let mut rows = matches
        .iter()
        .take(read.limit)
        .map(|(index, entry)| row(*index, entry, context, false))
        .collect::<Result<Vec<_>, _>>()?;
    let count = fitted_count(&rows, &matches, &window, read, context);
    rows.truncate(count);
    if let Some((index, entry)) = matches.first().filter(|_| rows.is_empty()) {
        rows.push(row(*index, entry, context, true)?);
    }
    context.require_fit(envelope(&rows, &matches, &window, read))
}

fn fitted_count(
    rows: &[Value],
    matches: &[&(u64, SessionLogEntry)],
    window: &EventWindow<'_>,
    read: &SequentialRead,
    context: &NavigationContext<'_>,
) -> usize {
    let (mut low, mut high, mut best) = (0, rows.len(), 0);
    while low <= high {
        let mid = low + (high - low) / 2;
        if context.fits(&envelope(&rows[..mid], matches, window, read)) {
            best = mid;
            low = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            high = mid - 1;
        }
    }
    best
}

fn envelope(
    rows: &[Value],
    matches: &[&(u64, SessionLogEntry)],
    window: &EventWindow<'_>,
    read: &SequentialRead,
) -> Value {
    let next = matches
        .get(rows.len())
        .map(|(index, _)| *index)
        .or_else(|| {
            window
                .capped
                .then(|| window.scanned_through.and_then(|i| i.checked_add(1)))
                .flatten()
        });
    let effective_max = match (read.index_max, window.scanned_through) {
        (Some(requested), Some(scanned)) => Some(requested.min(scanned)),
        (requested, scanned) => requested.or(scanned),
    };
    json!({"view":"outline","events":rows,"content_included":false,"truncated":next.is_some(),"next_index":next,"effective_index_max":effective_max,"scanned_through":window.scanned_through})
}

pub(super) fn one(
    index: u64,
    entry: &SessionLogEntry,
    context: &NavigationContext<'_>,
) -> Result<Value, String> {
    let read = ReadOptions {
        index_min: Some(index),
        index_max: Some(index),
        ..Default::default()
    }
    .resolve()?;
    let ReadMode::Sequential(sequence) = &read.mode else {
        return Err("expected an entry outline read".into());
    };
    page(
        &[(index, entry.clone())],
        false,
        Some(index),
        sequence,
        context,
    )
}

fn row(
    index: u64,
    entry: &SessionLogEntry,
    context: &NavigationContext<'_>,
    compact: bool,
) -> Result<Value, String> {
    let id = history_entry_id(index, entry, context)?;
    let mut value = json!({"id":id,"index":index,"type":super::super::entry_type(entry)});
    if compact {
        value["details_omitted"] = true.into();
        return Ok(value);
    }
    value["label"] = label(entry).into();
    value["content_pointers"] = json!(content_pointers(entry));
    if let SessionLogEntry::Message { role, .. } = entry {
        value["role"] = json!(role);
    }
    if matches!(
        entry,
        SessionLogEntry::Compress { .. }
            | SessionLogEntry::CompactRequest { .. }
            | SessionLogEntry::CompactResult { .. }
    ) {
        value["boundary"] = "compaction".into();
    }
    if matches!(entry, SessionLogEntry::TurnEnd { .. }) {
        value["boundary"] = "turn_end".into();
    }
    let tools = tools(entry);
    value["tools"] = json!(tools
        .iter()
        .take(TOOL_LABEL_LIMIT)
        .map(|(name, id)| {
            let mut tool = json!({"name":short(name)});
            if let Some(id) = id.filter(|id| id.len() <= CALL_ID_LABEL_BYTES) {
                tool["call_id"] = id.into();
            }
            tool
        })
        .collect::<Vec<_>>());
    value["tools_omitted"] = tools.len().saturating_sub(TOOL_LABEL_LIMIT).into();
    Ok(value)
}

fn tools(entry: &SessionLogEntry) -> Vec<(&str, Option<&str>)> {
    match entry {
        SessionLogEntry::ToolCalls { calls, .. } => calls
            .iter()
            .map(|call| (call.name.as_str(), call.id.as_deref()))
            .collect(),
        SessionLogEntry::ToolResults { results, .. } => results
            .iter()
            .map(|result| (result.name.as_str(), result.id.as_deref()))
            .collect(),
        _ => Vec::new(),
    }
}

fn label(entry: &SessionLogEntry) -> String {
    let text = match entry {
        SessionLogEntry::Message {
            content: MessageContent::Text(text),
            ..
        } => text,
        SessionLogEntry::ToolCalls { text, .. } => text,
        SessionLogEntry::Compress { prompt } => prompt,
        SessionLogEntry::Error { message, .. } => message,
        _ => super::super::entry_type(entry),
    };
    short(text)
}

fn short(text: &str) -> String {
    harnx_core::safety::sanitize_output_text(&text.chars().take(LABEL_CHARS).collect::<String>())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn content_pointers(entry: &SessionLogEntry) -> Vec<String> {
    match entry {
        SessionLogEntry::Message {
            content: MessageContent::Text(_),
            ..
        } => vec!["/content".into()],
        SessionLogEntry::Message {
            content: MessageContent::Array(parts),
            ..
        } => parts
            .iter()
            .enumerate()
            .filter(|(_, part)| matches!(part, MessageContentPart::Text { .. }))
            .take(POINTER_LIMIT)
            .map(|(i, _)| format!("/content/{i}/text"))
            .collect(),
        SessionLogEntry::ToolCalls { text, .. } if !text.is_empty() => vec!["/text".into()],
        SessionLogEntry::Compress { .. } => vec!["/prompt".into()],
        SessionLogEntry::ToolResults { results, .. } => result_pointers(results),
        _ => Vec::new(),
    }
}

fn result_pointers(results: &[harnx_core::session::ToolOutput]) -> Vec<String> {
    let mut pointers = Vec::new();
    for (i, result) in results.iter().enumerate().take(RESULT_POINTER_LIMIT) {
        pointers.push(format!("/results/{i}/output"));
        if let Some(parts) = result.output.get("content").and_then(Value::as_array) {
            for (j, _) in parts
                .iter()
                .enumerate()
                .filter(|(_, p)| p["type"] == "text" && p["text"].is_string())
                .take(TEXT_POINTER_LIMIT)
            {
                pointers.push(format!("/results/{i}/output/content/{j}/text"));
            }
        }
    }
    pointers
}
