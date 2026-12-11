use super::{
    entry_row, internal_error, invalid_params, page, tool_error, NavigationError,
    NavigationOptions, NavigationPage, OUTPUT_CAP,
};
use crate::{Entry, Index};
use serde::Serialize;
use serde_json::json;
use std::io::{self, Write};
const DEFAULT_ENTRY_LIMIT: usize = 200;
const MAX_ENTRY_LIMIT: usize = 1000;

pub(super) fn read(
    index: &Index,
    hit: bool,
    params: &NavigationOptions,
    structured: bool,
) -> Result<NavigationPage, NavigationError> {
    let max_depth = params.max_depth.unwrap_or(usize::MAX);
    let visible: Vec<_> = index
        .entries
        .iter()
        .filter(|e| e.depth <= max_depth)
        .collect();
    let start = params.offset.unwrap_or(1) - 1;
    if start > 0 && start >= visible.len() {
        return Err(invalid_params(
            "Outline offset is beyond the end of the entry list",
        ));
    }
    let (text, entries) = collect_page(&visible[start..], params, structured)?;
    if params.on_overflow == Some(crate::overflow::OverflowMode::Error)
        && (!index.complete
            || entries.len()
                < params
                    .limit
                    .unwrap_or(visible.len() - start)
                    .min(visible.len() - start))
    {
        return tool_error(crate::overflow::error_message(params.max_output_bytes,
            params.max_output_bytes.unwrap_or(OUTPUT_CAP).min(OUTPUT_CAP),
            "requested outline window exceeds byte/entry safety limits or syntax capture is incomplete"));
    }
    if entries.is_empty() && start < visible.len() {
        return tool_error(super::OUTLINE_ENTRY_TOO_LARGE);
    }
    let next = start + entries.len();
    let next_offset = (next < visible.len()).then_some(next + 1);
    let omitted = index.entries.len() - entries.len();
    let mut notes = index.notes.clone();
    let hidden = index.entries.len() - visible.len();
    if hidden > 0 {
        notes.push(format!(
            "{hidden} entries hidden by max_depth; increase max_depth to discover them"
        ));
    }
    if let Some(offset) = next_offset {
        notes.push(format!("{} more entries; use view=outline, offset={offset} with the same max_depth to continue", visible.len() - next));
    }
    // A model receives text blocks rather than structuredContent.
    notes.insert(0, format!("{} outline; parse_complete={}; {} indexed entries; {omitted} entries outside this page. IDs select original source. Ranges include Markdown subtrees.", index.format.name(), index.complete, index.entries.len()));
    let fields = json!({
        "text": text, "notes": notes,
        "language": index.format.name(), "snapshot": index.snapshot,
        "parse_complete": index.complete, "complete": index.complete && omitted == 0,
        "entries": entries, "total_entries": index.entries.len(),
        "omitted_entries": omitted, "next_offset": next_offset, "cache_hit": hit,
    });
    Ok(page(
        fields,
        format!(
            "Outlined {} ({} entries shown)",
            params.source_name,
            next - start
        ),
    ))
}

fn collect_page<'a>(
    visible: &[&'a Entry],
    params: &NavigationOptions,
    structured: bool,
) -> Result<(String, Vec<&'a Entry>), NavigationError> {
    let limit = params
        .limit
        .unwrap_or(DEFAULT_ENTRY_LIMIT)
        .min(MAX_ENTRY_LIMIT);
    let cap = params
        .max_output_bytes
        .unwrap_or(OUTPUT_CAP)
        .min(OUTPUT_CAP);
    let mut entries = Vec::new();
    let mut text = String::new();
    let mut size = 0;
    for entry in visible.iter().take(limit) {
        let row = entry_row(entry);
        let cost = if structured {
            encoded_len(entry)? + encoded_len(&row)?
        } else {
            row.len()
        };
        if size + cost > cap {
            break;
        }
        size += cost;
        text.push_str(&row);
        entries.push(*entry);
    }
    Ok((text, entries))
}

#[derive(Default)]
struct OutlineJsonByteCount(usize);

impl Write for OutlineJsonByteCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encoded_len(value: &impl Serialize) -> Result<usize, NavigationError> {
    let mut count = OutlineJsonByteCount::default();
    serde_json::to_writer(&mut count, value).map_err(|e| internal_error(e.to_string()))?;
    Ok(count.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_outline_rejects_incomplete_syntax_even_when_all_indexed_rows_fit() {
        use crate::navigation::{outline, NavigationError};
        use crate::overflow::OverflowMode;
        use crate::{parse, snapshot, Format};

        let source = "fn recovered() {}\nfn broken( {";
        let index = parse(Format::Rust, source, snapshot(Format::Rust, source)).unwrap();
        assert!(!index.complete, "fixture must have incomplete syntax");
        assert!(index.entries.iter().any(|entry| entry.name == "recovered"));
        let options = || NavigationOptions {
            offset: Some(1),
            limit: Some(index.entries.len()),
            max_depth: Some(1),
            max_output_bytes: Some(8192),
            ..Default::default()
        };
        for structured in [false, true] {
            for mode in [
                OverflowMode::Auto,
                OverflowMode::HeadTail,
                OverflowMode::Outline,
            ] {
                let page = outline(
                    &index,
                    false,
                    &NavigationOptions {
                        on_overflow: Some(mode),
                        ..options()
                    },
                    structured,
                )
                .unwrap();
                assert_eq!(page.fields["parse_complete"], false);
                assert_eq!(
                    page.fields["entries"].as_array().unwrap().len(),
                    index.entries.len()
                );
                assert_eq!(page.fields["omitted_entries"], 0);
                assert!(page.fields["next_offset"].is_null());
            }
            let strict = NavigationOptions {
                on_overflow: Some(OverflowMode::Error),
                ..options()
            };
            let error = outline(&index, false, &strict, structured).unwrap_err();
            assert!(
                matches!(error, NavigationError::Content(ref message)
                if message.contains("syntax capture is incomplete")),
                "{error:?}"
            );

            // Same explicit limits accept a complete index; syntax, not the
            // byte/entry/depth window, must cause the strict failure above.
            let source = "fn recovered() {}";
            let complete = parse(Format::Rust, source, snapshot(Format::Rust, source)).unwrap();
            let page = outline(&complete, false, &strict, structured).unwrap();
            assert_eq!(page.fields["complete"], true);
            assert_eq!(page.fields["entries"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn encoded_budget_counts_unicode_and_json_escaping() {
        let value = json!({"label":"é\"\\\n", "items":[1, null, true]});
        assert_eq!(
            encoded_len(&value).unwrap(),
            serde_json::to_vec(&value).unwrap().len()
        );
    }
}
