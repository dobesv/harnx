use super::{compact, node_text, Entry, Index};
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
    let parent = index.entries.iter().rev().find(|e| e.depth < level);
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
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..entries.len() {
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
