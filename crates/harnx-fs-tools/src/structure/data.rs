//! Syntactic JSON Pointer navigation. YAML streams are virtual arrays of documents;
//! aliases and merge keys remain source nodes and are never expanded.
use super::data_syntax::validate_tree;
use super::data_values::{content, key_text, kind, yaml_span};
use super::{compact, line_at, Entry, Format, Index, MAX_ENTRIES, MAX_QUALIFIED_BYTES};
use std::ops::Range;
use tree_sitter::Node;

struct DataUnit<'tree> {
    value: Option<Node<'tree>>,
    span: Range<usize>,
    component: String,
    parent: Option<usize>,
}

// qual:allow(iosp) — The bounded worklist tracks lexical parents while dispatching source-unit extraction.
pub(super) fn extract(root: Node<'_>, source: &str, index: &mut Index) {
    validate_tree(root, source, index);
    let mut pending = roots(root, source, index);
    while let Some(unit) = pending.pop() {
        if index.entries.len() >= MAX_ENTRIES {
            partial(index, "Data entry budget reached; selection is disabled.");
            break;
        }
        let value = unit.value.and_then(content);
        let ordinal = add_entry(&unit, value, source, index);
        if let Some(value) = value {
            let children = children(value, ordinal, source, index);
            if pending.len() + children.len() + index.entries.len() > MAX_ENTRIES {
                partial(index, "Data entry budget reached; selection is disabled.");
            }
            let room = MAX_ENTRIES.saturating_sub(pending.len() + index.entries.len());
            pending.extend(children.into_iter().take(room).rev());
        }
    }
}

fn roots<'tree>(root: Node<'tree>, source: &str, index: &mut Index) -> Vec<DataUnit<'tree>> {
    let mut cursor = root.walk();
    let nodes: Vec<_> = root
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment")
        .collect();
    if index.format == Format::Json {
        if nodes.len() != 1 {
            partial(
                index,
                "JSON requires exactly one root value; selection is disabled.",
            );
        }
        return nodes
            .first()
            .map(|&node| DataUnit {
                value: Some(node),
                span: node.byte_range(),
                component: String::new(),
                parent: None,
            })
            .into_iter()
            .collect();
    }
    let stream = index.push(Entry {
        id: String::new(),
        name: "(stream)".into(),
        qualified: String::new(),
        kind: "stream",
        signature: "YAML document stream".into(),
        depth: 1,
        start_line: 1,
        end_line: line_at(index, source.len().saturating_sub(1)),
        // A stream owns all original bytes, including whitespace the grammar
        // excludes from its root node's range.
        start_byte: 0,
        end_byte: source.len(),
    });
    nodes
        .into_iter()
        .filter(|n| n.kind() == "document")
        .enumerate()
        .map(|(i, node)| document_unit(node, i, stream))
        .take(MAX_ENTRIES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn document_unit(node: Node<'_>, ordinal: usize, parent: usize) -> DataUnit<'_> {
    let mut cursor = node.walk();
    let value = node
        .named_children(&mut cursor)
        .find(|n| matches!(n.kind(), "block_node" | "flow_node"));
    DataUnit {
        value,
        span: node.byte_range(),
        component: ordinal.to_string(),
        parent: Some(parent),
    }
}

fn add_entry(
    unit: &DataUnit<'_>,
    value: Option<Node<'_>>,
    source: &str,
    index: &mut Index,
) -> usize {
    let qualified = unit.parent.map_or_else(String::new, |p| {
        format!(
            "{}/{}",
            index.entries[p].qualified,
            unit.component.replace('~', "~0").replace('/', "~1")
        )
    });
    if qualified.len() > MAX_QUALIFIED_BYTES {
        partial(index, "Data path exceeds the index limit; outline paths are shortened and selection is disabled.");
    }
    let name = if unit.parent.is_none() {
        "(root)".into()
    } else {
        compact(&unit.component)
    };
    let depth = unit.parent.map_or(1, |p| index.entries[p].depth + 1);
    let span = if index.format == Format::Yaml {
        yaml_span(unit.span.clone(), source)
    } else {
        unit.span.clone()
    };
    let kind = kind(value);
    index.push(Entry {
        id: String::new(),
        name: name.clone(),
        qualified,
        kind,
        signature: format!(
            "{}: {kind}",
            serde_json::to_string(&name).unwrap_or_default()
        ),
        depth,
        start_line: line_at(index, span.start),
        end_line: line_at(index, span.end.saturating_sub(1).max(span.start)),
        start_byte: span.start,
        end_byte: span.end,
    })
}

fn children<'tree>(
    node: Node<'tree>,
    parent: usize,
    source: &str,
    index: &mut Index,
) -> Vec<DataUnit<'tree>> {
    let mut cursor = node.walk();
    let nodes = node
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment");
    match node.kind() {
        "object" | "block_mapping" | "flow_mapping" => nodes
            .take(MAX_ENTRIES + 1)
            .filter_map(|pair| mapping_unit(pair, parent, source, index))
            .collect(),
        "flow_pair" => mapping_unit(node, parent, source, index)
            .into_iter()
            .collect(),
        "array" | "block_sequence" | "flow_sequence" => nodes
            .take(MAX_ENTRIES + 1)
            .enumerate()
            .map(|(i, item)| {
                let value = if item.kind() == "block_sequence_item" {
                    let mut cursor = item.walk();
                    let value = item
                        .named_children(&mut cursor)
                        .find(|n| n.kind() != "comment");
                    value
                } else {
                    Some(item)
                };
                DataUnit {
                    value,
                    span: item.byte_range(),
                    component: i.to_string(),
                    parent: Some(parent),
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn mapping_unit<'tree>(
    pair: Node<'tree>,
    parent: usize,
    source: &str,
    index: &mut Index,
) -> Option<DataUnit<'tree>> {
    let is_pair = matches!(pair.kind(), "pair" | "block_mapping_pair" | "flow_pair");
    let key = if is_pair {
        pair.child_by_field_name("key")
    } else {
        Some(pair)
    };
    let component = match key {
        Some(key) => match key_text(key, source, index.format) {
            Some(key) => key,
            None => {
                partial(index, "Unsupported complex, tagged or aliased mapping key; outline is partial and selection is disabled.");
                return None;
            }
        },
        None => String::new(),
    };
    Some(DataUnit {
        value: if is_pair {
            pair.child_by_field_name("value")
        } else {
            None
        },
        span: pair.byte_range(),
        component,
        parent: Some(parent),
    })
}

pub(super) fn partial(index: &mut Index, note: &str) {
    index.complete = false;
    if !index.notes.iter().any(|n| n == note) {
        index.notes.push(note.to_string());
    }
}
