use super::{compact, line_at, node_text, Entry, Format, Index, MAX_ENTRIES};
use crate::segments::{graft, region_index, Placement};
use crate::size::human_size;
use std::ops::Range;
use std::time::Instant;
use tree_sitter::Node;

pub(super) fn heading(node: Node<'_>, source: &str, index: &mut Index) -> Option<usize> {
    if !matches!(node.kind(), "atx_heading" | "setext_heading") {
        return None;
    }
    // Quoted/list headings are examples/local structure, not document sections.
    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        if matches!(parent.kind(), "block_quote" | "list_item") {
            return None;
        }
        ancestor = parent.parent();
    }
    let mut cursor = node.walk();
    let label = node.child_by_field_name("heading_content");
    let marker = node
        .named_children(&mut cursor)
        .find(|n| n.kind().ends_with("marker") || n.kind().ends_with("underline"))?;
    let level = match marker.kind() {
        "setext_h1_underline" => 1,
        "setext_h2_underline" => 2,
        _ => node_text(marker, source).trim().len(),
    };
    let label = label.map_or("", |n| node_text(n, source)).trim();
    let label = if node.kind() == "atx_heading" {
        without_closing_marker(label)
    } else {
        label
    };
    let name = if label.is_empty() {
        "(untitled)".into()
    } else {
        compact(label)
    };
    let parent = index
        .entries
        .iter()
        .rev()
        .find(|e| e.kind == "section" && e.depth < level);
    let qualified = parent.map_or_else(|| name.clone(), |p| format!("{} > {name}", p.qualified));
    Some(index.push(Entry {
        id: String::new(),
        name: name.clone(),
        qualified,
        kind: "section",
        signature: name,
        depth: level,
        start_line: node.start_position().row + 1,
        end_line: 0,
        start_byte: {
            let start = node.start_byte();
            source[..start].rfind('\n').map_or(0, |p| p + 1)
        },
        end_byte: source.len(),
    }))
}

fn without_closing_marker(label: &str) -> &str {
    let prefix = label.trim_end_matches('#');
    if prefix.len() < label.len() && (prefix.is_empty() || prefix.ends_with([' ', '\t'])) {
        prefix.trim_end()
    } else {
        label
    }
}

// qual:allow(iosp) — The section stack closes source ranges while walking headings in source order.
pub(super) fn finish_sections(source: &str, entries: &mut [Entry]) {
    // Each heading owns its subtree up to the next equal-or-shallower heading.
    // Fence and fence-data entries already carry their own ranges.
    let sections: Vec<usize> = (0..entries.len())
        .filter(|&i| entries[i].kind == "section")
        .collect();
    let mut stack: Vec<usize> = Vec::new();
    for &i in &sections {
        while stack
            .last()
            .is_some_and(|&p| entries[p].depth >= entries[i].depth)
        {
            if let Some(p) = stack.pop() {
                entries[p].end_byte = entries[i].start_byte;
                entries[p].end_line = entries[i].start_line - 1;
            }
        }
        stack.push(i);
    }
    let end_line = source.lines().count();
    for i in stack {
        entries[i].end_line = end_line;
    }
}

/// A fenced code block becomes a `code` entry named `code[N]` (1-based, in
/// document order) under its enclosing section. A `json`, `yaml` or `ndjson`
/// fence whose content parses completely also gets its data entries, with paths
/// `<fence path>#<JSON Pointer>`, e.g. `Results > code[2]#/items/0`.
pub(super) fn fence(
    node: Node<'_>,
    source: &str,
    index: &mut Index,
    deadline: Instant,
) -> Option<usize> {
    if node.kind() != "fenced_code_block" {
        return None;
    }
    let section = index.entries.iter().rev().find(|e| e.kind == "section");
    let ordinal = index.entries.iter().filter(|e| e.kind == "code").count() + 1;
    let name = format!("code[{ordinal}]");
    let qualified = section.map_or_else(|| name.clone(), |s| format!("{} > {name}", s.qualified));
    let depth = section.map_or(1, |s| s.depth + 1);
    let (language, content) = fence_parts(node, source);
    let budget = MAX_ENTRIES.saturating_sub(index.entries.len() + 1);
    let region = fence_format(language.as_deref())
        .zip(content.clone())
        .and_then(|(format, span)| region_index(format, &source[span], index, budget, deadline));
    let summary = fence_summary(
        region.as_ref(),
        content.as_ref().map_or(0, |span| span.len()),
    );
    let start = node.start_byte();
    let start = source[..start].rfind('\n').map_or(0, |p| p + 1);
    let end = node.end_byte();
    let code = index.push(Entry {
        id: String::new(),
        name,
        qualified: qualified.clone(),
        kind: "code",
        signature: format!("{} {summary}", language.as_deref().unwrap_or("text")),
        depth,
        start_line: line_at(index, start),
        end_line: line_at(index, end.saturating_sub(1).max(start)),
        start_byte: start,
        end_byte: end,
    });
    if let (Some(region), Some(span)) = (region, content) {
        let prefix = format!("{qualified}#");
        let place = Placement {
            base: span.start,
            prefix: &prefix,
            depth_offset: depth - 1,
            root_name: None,
        };
        graft(index, region, &place);
    }
    Some(code)
}

/// The lowercased info-string language and the content byte range of a fence.
fn fence_parts(node: Node<'_>, source: &str) -> (Option<String>, Option<Range<usize>>) {
    let mut cursor = node.walk();
    let children: Vec<_> = node.named_children(&mut cursor).collect();
    let language = children
        .iter()
        .find(|n| n.kind() == "info_string")
        .and_then(|info| {
            let mut cursor = info.walk();
            let language = info
                .named_children(&mut cursor)
                .find(|n| n.kind() == "language");
            language
        })
        .map(|n| node_text(n, source).to_ascii_lowercase());
    let content = children
        .iter()
        .find(|n| n.kind() == "code_fence_content")
        .map(|n| n.byte_range());
    (language, content)
}

/// Data format indexed inside a fence with this info-string language.
fn fence_format(language: Option<&str>) -> Option<Format> {
    match language {
        Some("json") => Some(Format::Json),
        Some("yaml" | "yml") => Some(Format::Yaml),
        Some("ndjson" | "jsonl") => Some(Format::Ndjson),
        _ => None,
    }
}

/// Fence signature summary: the JSON root shape, a YAML document or NDJSON
/// record count, or the content size when the fence holds no indexed data.
fn fence_summary(region: Option<&Index>, bytes: usize) -> String {
    let size = human_size(bytes);
    match region {
        Some(region) if region.format == Format::Json => region
            .entries
            .first()
            .and_then(|root| root.signature.split_once(": "))
            .map_or(size, |(_, rest)| rest.to_string()),
        Some(region) => format!(
            "{}[{}] {size}",
            if region.format == Format::Yaml {
                "documents"
            } else {
                "records"
            },
            region.entries.iter().filter(|e| e.depth == 2).count()
        ),
        None => size,
    }
}

/// Headings and fences match by name or ` > ` path suffix; fence data entries
/// match only by path (`code[N]#/pointer`, optionally after section names).
pub(super) fn matches<'a>(index: &'a Index, selector: &str) -> Vec<&'a Entry> {
    let path = selector.contains(" > ") || selector.contains("]#");
    let suffix = format!(" > {selector}");
    index
        .entries
        .iter()
        .filter(|e| {
            if path {
                e.qualified == selector || e.qualified.ends_with(&suffix)
            } else {
                matches!(e.kind, "section" | "code") && e.name == selector
            }
        })
        .collect()
}
