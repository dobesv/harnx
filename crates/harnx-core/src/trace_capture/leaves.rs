//! Finding the payload strings a policy may cut, and cutting them.
//!
//! Only payload fields are visited: `content` of `text` and `reasoning`
//! parts, string leaves of `tool_call.arguments` and
//! `tool_call_response.response`, tool-definition `description` and string
//! leaves of `parameters`, and every string leaf of a tool value. Identity
//! fields and object keys are never visited, so they never change.

use serde_json::Value;

use super::ShrinkPolicy;

/// A cut string keeps at least this many bytes.
pub(super) const FLOOR: usize = 256;

const MARKER_PREFIX: &str = "…[truncated ";
const MARKER_SUFFIX: &str = " bytes]";

/// JSON Schema keywords inside tool `parameters` whose string values are
/// structure rather than prose. `enum` and `const` hold literals: cutting
/// two long enum values to the same prefix would make them duplicates,
/// which the schema forbids, so a definition that can't fit with them is
/// omitted instead.
const SCHEMA_KEYWORDS: [&str; 9] = [
    "type", "$ref", "$id", "$schema", "pattern", "format", "required", "enum", "const",
];

pub(super) type Visitor<'a> = dyn FnMut(&mut String) + 'a;

/// Visit every payload string of a whole attribute value.
// qual:allow(iosp) — the policy picks which visitor walks the value.
pub(super) fn visit_value(value: &mut Value, policy: ShrinkPolicy, f: &mut Visitor<'_>) {
    match (policy, value) {
        (ShrinkPolicy::ToolValue, value) => visit_all(value, f),
        (_, Value::Array(items)) => {
            for item in items {
                visit_element(item, policy, f);
            }
        }
        _ => {}
    }
}

/// Visit the payload strings of one element of an array-valued attribute:
/// a message, a system-instruction part or a tool definition.
// qual:allow(iosp) — the policy picks which visitor walks the element.
pub(super) fn visit_element(element: &mut Value, policy: ShrinkPolicy, f: &mut Visitor<'_>) {
    match policy {
        ShrinkPolicy::InputMessages | ShrinkPolicy::OutputMessages => {
            if let Some(parts) = element.get_mut("parts").and_then(Value::as_array_mut) {
                for part in parts {
                    visit_part(part, f);
                }
            }
        }
        ShrinkPolicy::SystemInstructions => visit_part(element, f),
        ShrinkPolicy::ToolDefinitions => visit_definition(element, f),
        ShrinkPolicy::ToolValue => visit_all(element, f),
    }
}

/// Visit the payload strings of one message part.
pub(super) fn visit_part(part: &mut Value, f: &mut Visitor<'_>) {
    let Some(fields) = part.as_object_mut() else {
        return;
    };
    let payload = match fields.get("type").and_then(Value::as_str) {
        Some("text" | "reasoning") => "content",
        Some("tool_call") => "arguments",
        Some("tool_call_response") => "response",
        _ => return,
    };
    if let Some(value) = fields.get_mut(payload) {
        visit_all(value, f);
    }
}

// qual:allow(iosp) — visits the two payload fields of a definition.
fn visit_definition(definition: &mut Value, f: &mut Visitor<'_>) {
    let Some(fields) = definition.as_object_mut() else {
        return;
    };
    if let Some(Value::String(description)) = fields.get_mut("description") {
        f(description);
    }
    if let Some(parameters) = fields.get_mut("parameters") {
        visit_schema(parameters, f);
    }
}

/// Keywords whose value maps names to schemas, so a key there is a name the
/// tool author chose (a property can be called `enum` or `type`).
const SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
];

// qual:allow(iosp) — recursive walk that skips structural schema keywords.
pub(super) fn visit_schema(value: &mut Value, f: &mut Visitor<'_>) {
    match value {
        Value::Object(fields) => {
            for (key, child) in fields.iter_mut() {
                match (key.as_str(), child) {
                    (key, _) if SCHEMA_KEYWORDS.contains(&key) => {}
                    (key, Value::Object(named)) if SCHEMA_MAPS.contains(&key) => {
                        named
                            .values_mut()
                            .for_each(|schema| visit_schema(schema, f));
                    }
                    // Draft-07 `dependencies` values are schemas or arrays of
                    // property names; only the schemas are visited.
                    ("dependencies", Value::Object(named)) => named
                        .values_mut()
                        .filter(|schema| schema.is_object())
                        .for_each(|schema| visit_schema(schema, f)),
                    (_, child) => visit_schema(child, f),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| visit_schema(item, f)),
        Value::String(text) => f(text),
        _ => {}
    }
}

fn visit_all(value: &mut Value, f: &mut Visitor<'_>) {
    match value {
        Value::Object(fields) => fields.values_mut().for_each(|child| visit_all(child, f)),
        Value::Array(items) => items.iter_mut().for_each(|item| visit_all(item, f)),
        Value::String(text) => f(text),
        _ => {}
    }
}

/// Bytes `text` takes once serde_json escapes it, without the quotes.
fn escaped_len(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

/// Bytes `text` takes as a serialized JSON string, quotes included.
pub(super) fn serialized_str_len(text: &str) -> usize {
    escaped_len(text) + 2
}

/// Where to cut `text` for `cap`: the last character boundary at or before
/// `cap`, or the first one after the floor when that would go below it.
fn cut_point(text: &str, cap: usize) -> usize {
    let mut end = cap.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if end < FLOOR {
        end = FLOOR.min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
    }
    end
}

fn marker_len(removed: usize) -> usize {
    let digits = removed.checked_ilog10().map_or(1, |log| log as usize + 1);
    MARKER_PREFIX.len() + digits + MARKER_SUFFIX.len()
}

/// Serialized size of `text` cut for `cap`, when cutting makes it smaller
/// than `full_len` (its current serialized size).
pub(super) fn cut_len(text: &str, cap: usize, full_len: usize) -> Option<usize> {
    if text.len() <= cap.max(FLOOR) {
        return None;
    }
    let end = cut_point(text, cap);
    let len = serialized_str_len(&text[..end]) + marker_len(text.len() - end);
    (len < full_len).then_some(len)
}

/// Bytes saved by cutting `text` for `cap`.
pub(super) fn cut_savings(text: &str, cap: usize, full_len: usize) -> usize {
    cut_len(text, cap, full_len).map_or(0, |len| full_len - len)
}

/// Cut `text` for `cap` and append `…[truncated N bytes]`, when that makes
/// it smaller.
pub(super) fn cut(text: &mut String, cap: usize) {
    if cut_len(text, cap, serialized_str_len(text)).is_none() {
        return;
    }
    let end = cut_point(text, cap);
    let removed = text.len() - end;
    text.truncate(end);
    text.push_str(MARKER_PREFIX);
    text.push_str(&removed.to_string());
    text.push_str(MARKER_SUFFIX);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_len_matches_serde_json() {
        let mut samples: Vec<String> = (0u32..0x80)
            .filter_map(char::from_u32)
            .map(String::from)
            .collect();
        samples.extend(
            [
                "é",
                "中",
                "😀",
                "\u{2028}",
                "\u{7f}",
                "a\"b\\c\n\t\r\u{8}\u{c}\u{1}",
            ]
            .map(String::from),
        );
        for sample in samples {
            let serialized = serde_json::to_string(&sample).unwrap();
            assert_eq!(serialized_str_len(&sample), serialized.len(), "{sample:?}");
        }
    }

    #[test]
    fn cut_len_matches_the_cut_string() {
        let text = "a\"\\\n😀é中\u{1}".repeat(200);
        for cap in FLOOR..text.len() {
            let mut cut_text = text.clone();
            cut(&mut cut_text, cap);
            let full = serialized_str_len(&text);
            let expected = cut_len(&text, cap, full).unwrap_or(full);
            assert_eq!(serialized_str_len(&cut_text), expected, "cap {cap}");
        }
    }
}
