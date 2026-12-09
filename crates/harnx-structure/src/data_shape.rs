//! Shape of data values without building entries: member counts, child
//! values and how many levels fit an entry budget.
use super::data_values::content;
use tree_sitter::Node;

/// Count units level by level and return how many levels fit in `budget`.
/// Roots always count as one level; if they alone overflow, extraction keeps
/// the first roots that fit and the index stays complete.
pub(crate) fn level_limit(roots: usize, mut level: Vec<Node<'_>>, budget: usize) -> usize {
    let mut total = roots;
    let mut levels = 1;
    while !level.is_empty() {
        let mut next = Vec::new();
        for node in &level {
            for child in child_values(*node) {
                total += 1;
                if total > budget {
                    return levels;
                }
                if let Some(child) = child {
                    next.push(child);
                }
            }
        }
        levels += 1;
        level = next;
    }
    usize::MAX
}

/// Child value nodes in the same order as [`children`], without decoding keys.
fn child_values(node: Node<'_>) -> Vec<Option<Node<'_>>> {
    let mut cursor = node.walk();
    let nodes = node
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment");
    match node.kind() {
        "object" | "block_mapping" | "flow_mapping" => nodes
            .map(|pair| {
                if matches!(pair.kind(), "pair" | "block_mapping_pair" | "flow_pair") {
                    pair.child_by_field_name("value").and_then(content)
                } else {
                    None
                }
            })
            .collect(),
        "flow_pair" => vec![node.child_by_field_name("value").and_then(content)],
        "array" | "block_sequence" | "flow_sequence" => nodes
            .map(|item| sequence_value(item).and_then(content))
            .collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn sequence_value(item: Node<'_>) -> Option<Node<'_>> {
    if item.kind() == "block_sequence_item" {
        let mut cursor = item.walk();
        let value = item
            .named_children(&mut cursor)
            .find(|n| n.kind() != "comment");
        value
    } else {
        Some(item)
    }
}

/// Number of direct members of a container value; zero for scalars.
pub(crate) fn child_count(node: Node<'_>) -> usize {
    match node.kind() {
        "flow_pair" => 1,
        "object" | "block_mapping" | "flow_mapping" | "array" | "block_sequence"
        | "flow_sequence" => {
            let mut cursor = node.walk();
            let count = node
                .named_children(&mut cursor)
                .filter(|n| n.kind() != "comment")
                .count();
            count
        }
        _ => 0,
    }
}

/// `array[12]`, `object{3}`, `mapping{2}`, `sequence[4]`; scalars keep their kind.
pub(crate) fn kind_summary(kind: &str, value: Option<Node<'_>>) -> String {
    let count = value.map_or(0, child_count);
    match kind {
        "array" | "sequence" => format!("{kind}[{count}]"),
        "object" | "mapping" => format!("{kind}{{{count}}}"),
        _ => kind.to_string(),
    }
}
