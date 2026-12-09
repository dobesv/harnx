//! Syntactic JSON Pointer navigation. YAML and NDJSON streams are virtual arrays
//! of documents/records; aliases and merge keys remain source nodes and are never
//! expanded.
use super::data_shape::{child_count, kind_summary, level_limit, sequence_value};
use super::data_syntax::validate_tree;
use super::data_values::{content, key_text, kind, yaml_span};
use super::{compact, line_at, Entry, Format, Index, MAX_QUALIFIED_BYTES};
use crate::size::human_size;
use std::ops::Range;
use std::time::Instant;
use tree_sitter::Node;

struct DataUnit<'tree> {
    value: Option<Node<'tree>>,
    span: Range<usize>,
    component: String,
    parent: Option<usize>,
    /// Zero-based level below the roots; used for depth limiting.
    level: usize,
}

/// Budget notes. JSON syntax resolves unindexed pointers on selection
/// (`data_resolve`); YAML can only select indexed entries.
const WIDTH_NOTES: [&str; 2] = [
    "Entry budget reached: later members of large containers have no outline row. Select them by JSON Pointer (for example /17), or read them with ordinary byte ranges.",
    "Entry budget reached: only the first members of large containers are indexed; later members have no outline row. Read them with ordinary byte or line ranges.",
];
const DEPTH_NOTES: [&str; 2] = [
    "Values below the indexed depth have no outline row. Select them by JSON Pointer (for example /0/name), or select an indexed ancestor.",
    "Values deeper than the indexed depth are omitted to stay within the entry budget; select an indexed ancestor to read them.",
];

fn budget_note(index: &mut Index, notes: [&str; 2]) {
    let note_text = notes[usize::from(!index.format.is_json_syntax())];
    note(index, note_text);
}

// qual:allow(iosp) — The bounded worklist tracks lexical parents while dispatching source-unit extraction.
/// Index the data tree under `root`. At most `budget` entries are added; when the
/// whole tree does not fit, deeper levels are omitted (with a note) so the index
/// stays complete and selectable. When the roots themselves do not fit, the
/// later roots are dropped with a width note; the index still stays complete.
pub(super) fn extract(
    root: Node<'_>,
    source: &str,
    index: &mut Index,
    budget: usize,
    deadline: Instant,
) {
    validate_tree(root, source, index, deadline);
    let limit = index.entries.len() + budget;
    let mut pending = roots(root, source, index);
    let room = limit.saturating_sub(index.entries.len());
    if pending.len() > room {
        // `pending` is reversed: keep the first records/documents.
        pending.drain(..pending.len() - room);
        budget_note(index, WIDTH_NOTES);
    }
    let root_values = pending
        .iter()
        .filter_map(|unit| unit.value.and_then(content))
        .collect();
    let levels = level_limit(pending.len(), root_values, room);
    let mut omitted_depth = false;
    let mut steps = 0usize;
    while let Some(unit) = pending.pop() {
        steps += 1;
        if steps.is_multiple_of(256) && Instant::now() > deadline {
            partial(index, "Structural indexing exceeded its time budget; outline is partial and selection is disabled.");
            break;
        }
        let value = unit.value.and_then(content);
        let ordinal = add_entry(&unit, value, source, index);
        let Some(value) = value else { continue };
        let room = limit.saturating_sub(pending.len() + index.entries.len());
        // Levels that fit completely are expanded; the first level that does
        // not fit is filled in document order until the budget runs out.
        if unit.level + 1 > levels || (unit.level + 1 == levels && room == 0) {
            omitted_depth |= child_count(value) > 0;
            continue;
        }
        let children = children(value, ordinal, unit.level + 1, source, index);
        if children.len() > room {
            budget_note(index, WIDTH_NOTES);
        }
        pending.extend(children.into_iter().take(room).rev());
    }
    if omitted_depth {
        budget_note(index, DEPTH_NOTES);
    }
}

impl<'tree> DataUnit<'tree> {
    /// A top-level value: the JSON root, an NDJSON record or a YAML document.
    fn root(
        value: Option<Node<'tree>>,
        span: Range<usize>,
        component: String,
        parent: Option<usize>,
    ) -> Self {
        Self {
            value,
            span,
            component,
            parent,
            level: 0,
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
        let node = nodes.first().copied();
        return node
            .map(|node| DataUnit::root(Some(node), node.byte_range(), String::new(), None))
            .into_iter()
            .collect();
    }
    let ndjson = index.format == Format::Ndjson;
    let stream = stream_entry(ndjson, nodes.len(), source, index);
    let units: Vec<_> = if ndjson {
        nodes
            .into_iter()
            .enumerate()
            .map(|(i, node)| {
                DataUnit::root(Some(node), node.byte_range(), i.to_string(), Some(stream))
            })
            .collect()
    } else {
        nodes
            .into_iter()
            .filter(|n| n.kind() == "document")
            .enumerate()
            .map(|(i, node)| document_unit(node, i, stream))
            .collect()
    };
    units.into_iter().rev().collect()
}

/// The virtual array row owning every NDJSON record or YAML document.
fn stream_entry(ndjson: bool, records: usize, source: &str, index: &mut Index) -> usize {
    let signature = if ndjson {
        format!("NDJSON records[{records}] {}", human_size(source.len()))
    } else {
        "YAML document stream".into()
    };
    index.push(Entry {
        id: String::new(),
        name: "(stream)".into(),
        qualified: String::new(),
        kind: "stream",
        signature,
        depth: 1,
        start_line: 1,
        end_line: line_at(index, source.len().saturating_sub(1)),
        // A stream owns all original bytes, including whitespace the grammar
        // excludes from its root node's range.
        start_byte: 0,
        end_byte: source.len(),
    })
}

fn document_unit(node: Node<'_>, ordinal: usize, parent: usize) -> DataUnit<'_> {
    let mut cursor = node.walk();
    let value = node
        .named_children(&mut cursor)
        .find(|n| matches!(n.kind(), "block_node" | "flow_node"));
    DataUnit::root(value, node.byte_range(), ordinal.to_string(), Some(parent))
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
    let summary = kind_summary(kind, value);
    // Sizes only on containers keep scalar rows short for fit().
    let signature = if summary == kind {
        format!(
            "{}: {kind}",
            serde_json::to_string(&name).unwrap_or_default()
        )
    } else {
        format!(
            "{}: {summary} {}",
            serde_json::to_string(&name).unwrap_or_default(),
            human_size(span.len())
        )
    };
    index.push(Entry {
        id: String::new(),
        name: name.clone(),
        qualified,
        kind,
        signature,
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
    level: usize,
    source: &str,
    index: &mut Index,
) -> Vec<DataUnit<'tree>> {
    let mut cursor = node.walk();
    let nodes = node
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment");
    let limit = crate::MAX_ENTRIES + 1;
    match node.kind() {
        "object" | "block_mapping" | "flow_mapping" => nodes
            .take(limit)
            .filter_map(|pair| mapping_unit(pair, parent, level, source, index))
            .collect(),
        "flow_pair" => mapping_unit(node, parent, level, source, index)
            .into_iter()
            .collect(),
        "array" | "block_sequence" | "flow_sequence" => nodes
            .take(limit)
            .enumerate()
            .map(|(i, item)| DataUnit {
                value: sequence_value(item),
                span: item.byte_range(),
                component: i.to_string(),
                parent: Some(parent),
                level,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn mapping_unit<'tree>(
    pair: Node<'tree>,
    parent: usize,
    level: usize,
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
        level,
    })
}

pub(super) fn partial(index: &mut Index, message: &str) {
    index.complete = false;
    note(index, message);
}

pub(super) fn note(index: &mut Index, message: &str) {
    if !index.notes.iter().any(|n| n == message) {
        index.notes.push(message.to_string());
    }
}
