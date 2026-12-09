//! NDJSON detection, the mixed prose/JSON segmenter, and grafting of data
//! regions (Markdown fences, JSON segments) into an enclosing index.
//!
//! A mixed segment is JSON only after one complete strict `serde_json` value
//! parses from a line whose first non-whitespace character is `{` or `[`, and
//! nothing but more such values or whitespace follows it on its last line. So
//! `[INFO] started` stays text. JSON that starts mid-line is not segmented.
use crate::data::{self, note};
use crate::resolve::is_heading;
use crate::{line_at, parse_tree, Entry, Format, Index, PARSE_BUDGET};
use serde::de::IgnoredAny;
use std::ops::Range;
use std::time::Instant;

const MIN_NDJSON_RECORDS: usize = 2;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Segment {
    Text(Range<usize>),
    Json(Range<usize>),
}

/// Every non-blank line is one complete JSON object or array, with at least two records.
pub(crate) fn is_ndjson(source: &str) -> bool {
    let mut records = 0;
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(['{', '[']) || serde_json::from_str::<IgnoredAny>(line).is_err() {
            return false;
        }
        records += 1;
    }
    records >= MIN_NDJSON_RECORDS
}

/// True when at least one line starts a complete JSON object or array.
pub(crate) fn has_json_segment(source: &str) -> bool {
    let deadline = Instant::now() + PARSE_BUDGET;
    let mut pos = 0;
    while pos < source.len() {
        if Instant::now() > deadline {
            return false;
        }
        let end = line_end(source, pos);
        if json_run(source, pos, end).is_some() {
            return true;
        }
        pos = end;
    }
    false
}

/// Split `source` into text paragraphs and JSON values. `None` means the
/// deadline expired.
pub(crate) fn segment(source: &str, deadline: Instant) -> Option<Vec<Segment>> {
    let mut splitter = Splitter::default();
    let mut pos = 0;
    while pos < source.len() {
        if Instant::now() > deadline {
            return None;
        }
        let end = line_end(source, pos);
        pos = match json_run(source, pos, end) {
            Some(values) => splitter.json(source, pos, values),
            None => splitter.text_line(&source[pos..end], pos, end),
        };
    }
    splitter.flush(source.len());
    Some(splitter.segments)
}

/// Accumulates segments; an open text paragraph starts at `text_start`.
#[derive(Default)]
struct Splitter {
    segments: Vec<Segment>,
    text_start: Option<usize>,
}

impl Splitter {
    fn flush(&mut self, end: usize) {
        if let Some(start) = self.text_start.take().filter(|&start| start < end) {
            self.segments.push(Segment::Text(start..end));
        }
    }

    /// Record a run of JSON values starting at `pos`; returns the next line start.
    fn json(&mut self, source: &str, pos: usize, values: Vec<Range<usize>>) -> usize {
        self.flush(pos);
        let last = values.last().map_or(pos, |value| value.end);
        self.segments.extend(values.into_iter().map(Segment::Json));
        line_end(source, last)
    }

    /// Blank lines end a paragraph and headings start one; returns `end`.
    fn text_line(&mut self, line: &str, pos: usize, end: usize) -> usize {
        if line.trim().is_empty() || is_heading(line) {
            self.flush(pos);
        }
        if !line.trim().is_empty() && self.text_start.is_none() {
            self.text_start = Some(pos);
        }
        end
    }
}

/// Byte just past the newline ending the line containing `pos`.
fn line_end(source: &str, pos: usize) -> usize {
    source[pos..]
        .find('\n')
        .map_or(source.len(), |i| pos + i + 1)
}

/// JSON values starting at the first non-whitespace byte of the line
/// `line..line_end`, with only whitespace after the last one on its line.
fn json_run(source: &str, line: usize, line_end: usize) -> Option<Vec<Range<usize>>> {
    let indent = source[line..line_end]
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    let mut pos = line + indent;
    if !source[pos..].starts_with(['{', '[']) {
        return None;
    }
    let mut values = Vec::new();
    loop {
        let mut stream =
            serde_json::Deserializer::from_str(&source[pos..]).into_iter::<IgnoredAny>();
        stream.next()?.ok()?;
        let end = pos + stream.byte_offset();
        values.push(pos..end);
        let gap = source[end..]
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t' | b'\r'))
            .count();
        pos = end + gap;
        match source.as_bytes().get(pos) {
            None | Some(b'\n') => return Some(values),
            Some(b'{' | b'[') => continue,
            Some(_) => return None,
        }
    }
}

/// Index a data region on its own. Returns `None` unless it parses completely
/// within `budget` entries and the deadline; a broken region never makes the
/// enclosing index partial.
pub(crate) fn region_index(
    format: Format,
    text: &str,
    parent: &Index,
    budget: usize,
    deadline: Instant,
) -> Option<Index> {
    let tree = parse_tree(format, text, deadline)?;
    if tree.root_node().has_error() {
        return None;
    }
    let mut region = Index::new(format, parent.snapshot.clone(), text);
    data::extract(tree.root_node(), text, &mut region, budget, deadline);
    let useful = region
        .entries
        .iter()
        .any(|entry| !entry.qualified.is_empty())
        || format == Format::Json;
    (region.complete && useful).then_some(region)
}

/// Where grafted region entries land in the enclosing index.
pub(crate) struct Placement<'a> {
    /// Byte offset of the region in the enclosing source.
    pub base: usize,
    /// Prepended to every region path.
    pub prefix: &'a str,
    /// Added to every region depth.
    pub depth_offset: usize,
    /// New name for the region root (empty path); `None` drops the root.
    pub root_name: Option<&'a str>,
}

/// Copy `region` entries into `index` at `place`.
pub(crate) fn graft(index: &mut Index, region: Index, place: &Placement<'_>) {
    let Placement {
        base,
        prefix,
        depth_offset,
        root_name,
    } = *place;
    for message in &region.notes {
        note(index, message);
    }
    for entry in region.entries {
        let is_root = entry.qualified.is_empty();
        let (name, signature) = match (is_root, root_name) {
            (true, None) => continue,
            (true, Some(name)) => {
                let old = serde_json::to_string(&entry.name).unwrap_or_default();
                let new = serde_json::to_string(name).unwrap_or_default();
                let signature = match entry.signature.strip_prefix(&old) {
                    Some(rest) => format!("{new}{rest}"),
                    None => entry.signature,
                };
                (name.to_string(), signature)
            }
            (false, _) => (entry.name, entry.signature),
        };
        let start = entry.start_byte + base;
        let end = entry.end_byte + base;
        index.push(Entry {
            id: String::new(),
            name,
            qualified: format!("{prefix}{}", entry.qualified),
            kind: entry.kind,
            signature,
            depth: entry.depth + depth_offset,
            start_line: line_at(index, start),
            end_line: line_at(index, end.saturating_sub(1).max(start)),
            start_byte: start,
            end_byte: end,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(source: &str) -> Vec<(&'static str, &str)> {
        segment(source, Instant::now() + PARSE_BUDGET)
            .unwrap()
            .into_iter()
            .map(|segment| match segment {
                Segment::Text(span) => ("text", &source[span]),
                Segment::Json(span) => ("json", &source[span]),
            })
            .collect()
    }

    #[test]
    fn log_brackets_stay_text_and_line_start_json_becomes_segments() {
        let source = "[INFO] starting\n[WARN] slow\n\nResult:\n  {\"a\": [1, 2]}\n[1][2]\n[3] trailing words\n# Done\nbye\n";
        assert_eq!(
            spans(source),
            vec![
                ("text", "[INFO] starting\n[WARN] slow\n"),
                ("text", "Result:\n"),
                ("json", "{\"a\": [1, 2]}"),
                ("json", "[1]"),
                ("json", "[2]"),
                ("text", "[3] trailing words\n"),
                ("text", "# Done\nbye\n"),
            ]
        );
        assert!(!has_json_segment("[INFO] x\n[WARN] y\n"));
        assert!(has_json_segment("note\n{\"a\":1}\n"));
    }

    #[test]
    fn ndjson_needs_two_complete_container_records() {
        assert!(is_ndjson("{\"a\":1}\n\n[2]\n"));
        assert!(!is_ndjson("{\"a\":1}\n"));
        assert!(!is_ndjson("1\n2\n"));
        assert!(!is_ndjson("{\"a\":1}\n[INFO] x\n"));
    }
}
