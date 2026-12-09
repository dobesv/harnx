//! Outline of mixed prose/JSON text: one `stream` root, then a row per
//! segment from [`segment`]. JSON segments that index within budget get their
//! data entries under `/<i>`; text segments show a one-line preview.
use crate::data::partial;
use crate::segments::{graft, region_index, segment, Placement, Segment};
use crate::size::human_size;
use crate::{compact, line_at, Entry, Format, Index, MAX_ENTRIES};
use std::ops::Range;
use std::time::Instant;

const TEXT_PREVIEW_BYTES: usize = 60;
const DEADLINE_NOTE: &str =
    "Structural indexing exceeded its time budget; outline is partial and selection is disabled.";
const SEGMENT_BUDGET_NOTE: &str = "Entry budget reached: later segments have no outline row. Select them by JSON Pointer (for example /12 or /12/key).";

pub(crate) fn extract_mixed(source: &str, index: &mut Index, deadline: Instant) {
    let Some(segments) = segment(source, deadline) else {
        partial(index, DEADLINE_NOTE);
        return;
    };
    let stream = push_mixed_root(index, source, segments.len());
    let mixed = Mixed {
        source,
        depth: index.entries[stream].depth + 1,
        deadline,
    };
    for (i, segment) in segments.into_iter().enumerate() {
        if Instant::now() > deadline {
            partial(index, DEADLINE_NOTE);
            return;
        }
        if index.entries.len() >= MAX_ENTRIES {
            // Later segments stay selectable: `data_resolve` finds `/<i>`
            // by re-segmenting the source.
            index.notes.push(SEGMENT_BUDGET_NOTE.into());
            return;
        }
        match segment {
            Segment::Text(span) => {
                let first = source[span.clone()].lines().next().unwrap_or_default();
                let detail = format!("{} | {}", human_size(span.len()), preview_line(first));
                push_span(index, segment_row(i, "text", &detail), mixed.depth, span);
            }
            Segment::Json(span) => push_json_segment(index, &mixed, i, span),
        }
    }
}

/// Shared context for the segments of one mixed source.
struct Mixed<'a> {
    source: &'a str,
    /// Depth of segment entries (one below the stream root).
    depth: usize,
    deadline: Instant,
}

fn push_mixed_root(index: &mut Index, source: &str, segments: usize) -> usize {
    index.push(Entry {
        id: String::new(),
        name: "(mixed)".into(),
        qualified: String::new(),
        kind: "stream",
        signature: format!("mixed segments[{segments}] {}", human_size(source.len())),
        depth: 1,
        start_line: 1,
        end_line: line_at(index, source.len().saturating_sub(1)),
        start_byte: 0,
        end_byte: source.len(),
    })
}

/// A JSON segment gets its data entries under `/<i>`; when it can't be
/// indexed within budget it becomes a single `json` row.
fn push_json_segment(index: &mut Index, mixed: &Mixed<'_>, i: usize, span: Range<usize>) {
    let budget = MAX_ENTRIES - index.entries.len();
    let text = &mixed.source[span.clone()];
    let Some(region) = region_index(Format::Json, text, index, budget, mixed.deadline) else {
        // A region that ran out of time is not the same as unindexable JSON:
        // the outline can't claim to be complete.
        if Instant::now() > mixed.deadline {
            partial(index, DEADLINE_NOTE);
        }
        let row = segment_row(i, "json", &human_size(span.len()));
        push_span(index, row, mixed.depth, span);
        return;
    };
    let name = i.to_string();
    let prefix = format!("/{i}");
    let place = Placement {
        base: span.start,
        prefix: &prefix,
        depth_offset: mixed.depth - 1,
        root_name: Some(&name),
    };
    graft(index, region, &place);
}

/// Row for segment `i`, e.g. `"3": text 1.2 KiB | first line`.
fn segment_row(i: usize, kind: &'static str, detail: &str) -> SpanRow {
    let name = i.to_string();
    SpanRow {
        signature: format!(
            "{}: {kind} {detail}",
            serde_json::to_string(&name).unwrap_or_default()
        ),
        qualified: format!("/{i}"),
        name,
        kind,
    }
}

fn preview_line(line: &str) -> String {
    let line = compact(line);
    if line.len() <= TEXT_PREVIEW_BYTES {
        return line;
    }
    let mut end = TEXT_PREVIEW_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

/// Display fields of an entry covering a whole segment.
struct SpanRow {
    name: String,
    qualified: String,
    kind: &'static str,
    signature: String,
}

fn push_span(index: &mut Index, row: SpanRow, depth: usize, span: Range<usize>) -> usize {
    index.push(Entry {
        id: String::new(),
        name: row.name,
        qualified: row.qualified,
        kind: row.kind,
        signature: row.signature,
        depth,
        start_line: line_at(index, span.start),
        end_line: line_at(index, span.end.saturating_sub(1).max(span.start)),
        start_byte: span.start,
        end_byte: span.end,
    })
}
