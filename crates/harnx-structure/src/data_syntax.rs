//! Grammar compatibility and strict JSON lexical validation, with original ranges.
use super::{data::partial, node_text, Format, Index, MAX_NODES};
use std::borrow::Cow;
use tree_sitter::{Node, TreeCursor};

#[derive(Clone, Copy)]
enum JsonQuoteState {
    Outside,
    Quoted,
    Escaped,
}

pub(super) fn parser_source(format: Format, source: &str) -> Cow<'_, [u8]> {
    let mut bytes = Cow::Borrowed(source.as_bytes());
    if format != Format::Json {
        return bytes;
    }
    // tree-sitter-json 0.24.8 omits '+' from its exponent sign grammar.
    // Substitute an ASCII zero only in the parser's input (1e+3 -> 1e03).
    // Widths/ranges remain identical; validation, IDs and selections use original
    // bytes, so this does not change numeric values or accept invalid JSON.
    use JsonQuoteState::{Escaped, Outside, Quoted};
    let mut state = Outside;
    for (i, byte) in source.bytes().enumerate() {
        match (state, byte) {
            (Outside, b'"') => state = Quoted,
            (Outside, b'+') if positive_exponent(source.as_bytes(), i) => bytes.to_mut()[i] = b'0',
            (Quoted, b'\\') => state = Escaped,
            (Quoted, b'"') => state = Outside,
            (Escaped, _) => state = Quoted,
            _ => {}
        }
    }
    bytes
}

fn positive_exponent(bytes: &[u8], i: usize) -> bool {
    i > 0 && matches!(bytes[i - 1], b'e' | b'E') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
}

pub(super) fn validate_tree(root: Node<'_>, source: &str, index: &mut Index) {
    let mut cursor = root.walk();
    let mut visited = 0;
    let mut covered = 0;
    loop {
        visited += 1;
        if visited > MAX_NODES {
            partial(
                index,
                "Data syntax node budget reached; selection is disabled.",
            );
            return;
        }
        if index.format == Format::Json
            && (!valid_json_node(cursor.node(), source)
                || !valid_json_gap(cursor.node(), source, &mut covered))
        {
            partial(
                index,
                "Input is not strict JSON; outline is partial and selection is disabled.",
            );
        }
        if !next_node(&mut cursor) {
            break;
        }
    }
    if index.format == Format::Json && !json_whitespace(&source.as_bytes()[covered..]) {
        partial(
            index,
            "Input is not strict JSON; outline is partial and selection is disabled.",
        );
    }
}

fn json_whitespace(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn valid_json_gap(node: Node<'_>, source: &str, covered: &mut usize) -> bool {
    if node.child_count() != 0 {
        return true;
    }
    // The grammar's whitespace regex also accepts non-JSON whitespace. Check
    // gaps between leaves; whitespace inside string nodes is validated separately.
    let valid = json_whitespace(&source.as_bytes()[*covered..node.start_byte()]);
    *covered = node.end_byte();
    valid
}

fn valid_json_node(node: Node<'_>, source: &str) -> bool {
    match node.kind() {
        "comment" => false,
        "string" => serde_json::from_str::<String>(node_text(node, source)).is_ok(),
        "number" => serde_json::from_str::<serde::de::IgnoredAny>(node_text(node, source)).is_ok(),
        _ => true,
    }
}

fn next_node(cursor: &mut TreeCursor<'_>) -> bool {
    if cursor.goto_first_child() {
        return true;
    }
    loop {
        if cursor.goto_next_sibling() {
            return true;
        }
        if !cursor.goto_parent() {
            return false;
        }
    }
}
