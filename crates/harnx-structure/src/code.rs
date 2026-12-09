use super::{compact, line_at, node_text, Entry, Format, Index};
use tree_sitter::Node;

struct Definition<'a> {
    node: Node<'a>,
    name: String,
    kind: &'static str,
}

pub(super) fn definition(
    node: Node<'_>,
    source: &str,
    parent: Option<usize>,
    index: &mut Index,
) -> Option<usize> {
    let mut def = describe(node, source, index.format)?;
    if def.kind == "function"
        && parent.is_some_and(|i| matches!(index.entries[i].kind, "class" | "impl" | "trait"))
    {
        def.kind = "method";
    }
    let range = source_range(def.node, source, index.format);
    let separator = if index.format == Format::Python {
        "."
    } else {
        "::"
    };
    let qualified = parent.map_or_else(
        || def.name.clone(),
        |i| format!("{}{separator}{}", index.entries[i].qualified, def.name),
    );
    let signature_node = callable_header(def.node).unwrap_or(def.node);
    let header_end = signature_end(signature_node);
    // Type aliases/fields can contain very large object literals. Limit before
    // whitespace normalization as well as afterwards.
    let header = &source[def.node.start_byte()..header_end];
    let signature = compact(header);
    let end_line = line_at(index, range.end.saturating_sub(1));
    Some(index.push(Entry {
        id: String::new(),
        name: def.name,
        qualified,
        kind: def.kind,
        signature,
        depth: parent.map_or(1, |i| index.entries[i].depth + 1),
        start_line: line_at(index, range.start),
        end_line,
        start_byte: range.start,
        end_byte: range.end,
    }))
}

fn signature_end(node: Node<'_>) -> usize {
    if let Some(body) = node.child_by_field_name("body") {
        return body.start_byte();
    }
    match node.kind() {
        "object_type" => node.start_byte(),
        "macro_definition" => {
            let mut cursor = node.walk();
            let first_rule = node
                .named_children(&mut cursor)
                .find(|n| n.kind() == "macro_rule");
            first_rule.map_or(node.end_byte(), |rule| rule.start_byte())
        }
        _ => node.end_byte(),
    }
}

fn callable_header(node: Node<'_>) -> Option<Node<'_>> {
    let mut value = node.child_by_field_name("value")?;
    // Follow nested component wrappers without traversing their function bodies.
    loop {
        value = unwrapped_expression(value);
        if value.kind() != "call_expression" {
            break;
        }
        let Some(arguments) = value.child_by_field_name("arguments") else {
            break;
        };
        let mut cursor = arguments.walk();
        // memo's second argument is a comparator, not the wrapped component.
        let Some(first) = arguments
            .named_children(&mut cursor)
            .find(|n| n.kind() != "comment")
        else {
            break;
        };
        value = first;
    }
    Some(value)
}

fn unwrapped_expression(mut node: Node<'_>) -> Node<'_> {
    while matches!(
        node.kind(),
        "parenthesized_expression" | "as_expression" | "satisfies_expression"
    ) {
        let mut cursor = node.walk();
        let Some(first) = node
            .named_children(&mut cursor)
            .find(|n| n.kind() != "comment")
        else {
            break;
        };
        node = first;
    }
    node
}

fn describe<'a>(node: Node<'a>, source: &str, format: Format) -> Option<Definition<'a>> {
    let kind = match format {
        Format::Rust => rust_kind(node.kind())?,
        Format::Python => match node.kind() {
            "class_definition" => "class",
            "function_definition" => "function",
            _ => return None,
        },
        Format::TypeScript | Format::Tsx => return typescript(node, source),
        Format::Markdown | Format::Json | Format::Yaml | Format::Ndjson | Format::Mixed => {
            return None
        }
    };
    let name = if node.kind() == "impl_item" {
        let ty = node.child_by_field_name("type")?;
        let ty = compact(node_text(ty, source));
        node.child_by_field_name("trait").map_or(ty.clone(), |t| {
            format!("{ty} as {}", compact(node_text(t, source)))
        })
    } else {
        compact(node_text(node.child_by_field_name("name")?, source))
    };
    Some(Definition { node, name, kind })
}

fn rust_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "mod_item" => Some("module"),
        "struct_item" => Some("struct"),
        "enum_item" => Some("enum"),
        "union_item" => Some("union"),
        "trait_item" => Some("trait"),
        "impl_item" => Some("impl"),
        "function_item" | "function_signature_item" => Some("function"),
        "type_item" | "associated_type" => Some("type"),
        "macro_definition" => Some("macro"),
        _ => None,
    }
}

fn typescript<'a>(node: Node<'a>, source: &str) -> Option<Definition<'a>> {
    let kind = match node.kind() {
        "interface_declaration" => "interface",
        "type_alias_declaration" => "type",
        "class_declaration" | "abstract_class_declaration" | "class" => "class",
        "function_declaration" | "generator_function_declaration" | "function_signature" => {
            "function"
        }
        "method_definition" | "method_signature" | "abstract_method_signature" => "method",
        "enum_declaration" => "enum",
        "internal_module" => "module",
        "variable_declarator" | "public_field_definition" => {
            let value = node.child_by_field_name("value")?;
            if !callable(value, source) {
                return None;
            }
            "function"
        }
        _ => return None,
    };
    let name = compact(node_text(node.child_by_field_name("name")?, source));
    Some(Definition { node, name, kind })
}

fn callable(node: Node<'_>, source: &str) -> bool {
    let node = unwrapped_expression(node);
    match node.kind() {
        "arrow_function" | "function_expression" | "generator_function" => true,
        "call_expression" => node.child_by_field_name("function").is_some_and(|f| {
            matches!(
                node_text(f, source),
                "memo" | "forwardRef" | "React.memo" | "React.forwardRef"
            )
        }),
        _ => false,
    }
}

fn source_range(node: Node<'_>, source: &str, format: Format) -> std::ops::Range<usize> {
    let mut outer = node;
    if let Some(parent) = node.parent() {
        if matches!(parent.kind(), "decorated_definition" | "export_statement")
            || (matches!(
                parent.kind(),
                "lexical_declaration" | "variable_declaration"
            ) && parent.named_child_count() == 1)
        {
            outer = parent;
        }
    }
    if let Some(parent) = outer.parent().filter(|n| n.kind() == "export_statement") {
        outer = parent;
    }
    let mut start = associated_start(outer, source, format);
    let line_start = source[..start].rfind('\n').map_or(0, |p| p + 1);
    if source[line_start..start].trim().is_empty() {
        start = line_start;
    }
    let mut end = outer.end_byte();
    let line_end = source[end..]
        .find('\n')
        .map_or(source.len(), |p| end + p + 1);
    if source[end..line_end].trim().is_empty() {
        end = line_end;
    }
    start..end
}

fn attached_prefix(node: Node<'_>, source: &str) -> bool {
    if matches!(node.kind(), "attribute_item" | "decorator") {
        return true;
    }
    let text = node_text(node, source);
    matches!(node.kind(), "line_comment" | "block_comment" | "comment")
        && (text.starts_with("///") || text.starts_with("/**") || text.starts_with('#'))
}

fn associated_start(outer: Node<'_>, source: &str, format: Format) -> usize {
    let mut start = outer.start_byte();
    let mut previous = outer.prev_named_sibling();
    while let Some(sibling) = previous.filter(|s| attached_prefix(*s, source)) {
        let gap = &source[sibling.end_byte()..start];
        // Rust outer attributes/doc comments remain attached across blank lines.
        let adjacent = format == Format::Rust || gap.bytes().filter(|&b| b == b'\n').count() <= 1;
        if gap.trim().is_empty() && adjacent {
            start = sibling.start_byte();
            previous = sibling.prev_named_sibling();
        } else {
            break;
        }
    }
    start
}
