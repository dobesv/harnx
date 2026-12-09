//! Value kinds, scalar key decoding and original YAML source boundaries.
use super::{node_text, Format};
use std::ops::Range;
use tree_sitter::Node;

pub(super) fn content(mut node: Node<'_>) -> Option<Node<'_>> {
    while matches!(node.kind(), "block_node" | "flow_node" | "plain_scalar") {
        let mut cursor = node.walk();
        node = node
            .named_children(&mut cursor)
            .find(|n| !matches!(n.kind(), "anchor" | "tag" | "comment"))?;
    }
    Some(node)
}

pub(super) fn kind(node: Option<Node<'_>>) -> &'static str {
    match node.map(|n| n.kind()) {
        Some("object") => "object",
        Some("block_mapping" | "flow_mapping" | "flow_pair") => "mapping",
        Some("array") => "array",
        Some("block_sequence" | "flow_sequence") => "sequence",
        Some(
            "string"
            | "string_scalar"
            | "double_quote_scalar"
            | "single_quote_scalar"
            | "block_scalar",
        ) => "string",
        Some("number" | "integer_scalar" | "float_scalar") => "number",
        Some("true" | "false" | "boolean_scalar") => "boolean",
        Some("null" | "null_scalar") | None => "null",
        Some("alias") => "alias",
        _ => "scalar",
    }
}

pub(super) fn yaml_span(mut span: Range<usize>, source: &str) -> Range<usize> {
    let line_start = source[..span.start].rfind('\n').map_or(0, |p| p + 1);
    if source[line_start..span.start]
        .bytes()
        .all(|b| matches!(b, b' ' | b'\t'))
    {
        span.start = line_start;
    }
    if source[..span.end].ends_with('\n') {
        return span;
    }
    let line_end = source[span.end..]
        .find('\n')
        .map_or(source.len(), |p| span.end + p);
    let trailing = source[span.end..line_end].trim();
    if trailing.is_empty() || trailing.starts_with('#') {
        span.end = (line_end + usize::from(line_end < source.len())).min(source.len());
    }
    span
}

pub(super) fn key_text(node: Node<'_>, source: &str, format: Format) -> Option<String> {
    if format.is_json_syntax() {
        return serde_json::from_str(node_text(node, source)).ok();
    }
    let value = scalar_key_node(node)?;
    if !matches!(
        kind(Some(value)),
        "string" | "number" | "boolean" | "null" | "scalar"
    ) {
        return None;
    }
    // Decode scalar spelling only: never deserialize a container or resolve an alias.
    let text = node_text(value, source);
    let decoded: serde_yaml::Value = serde_yaml::from_str(text).ok()?;
    match decoded {
        serde_yaml::Value::String(key) => Some(key),
        serde_yaml::Value::Null | serde_yaml::Value::Bool(_) | serde_yaml::Value::Number(_) => {
            Some(text.to_string())
        }
        _ => None,
    }
}

fn scalar_key_node(mut node: Node<'_>) -> Option<Node<'_>> {
    while matches!(node.kind(), "block_node" | "flow_node" | "plain_scalar") {
        let mut cursor = node.walk();
        let mut value = None;
        for child in node.named_children(&mut cursor) {
            if child.kind() == "tag" {
                return None;
            }
            if !matches!(child.kind(), "anchor" | "comment") {
                value = Some(child);
            }
        }
        node = value?;
    }
    Some(node)
}
