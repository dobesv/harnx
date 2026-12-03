//! `trace_capture::shrink` keeps GenAI content attributes valid against the
//! upstream semconv JSON schemas (vendored in
//! `tests/fixtures/semconv-genai/`, pinned commit in its README) while fitting
//! them under the byte cap.

use harnx_core::trace_capture::{
    omitted_placeholder, serialized_len, shrink, ShrinkPolicy, Shrunk, TRUNCATION_FLOOR_BYTES,
};
use serde_json::{json, Value};

const INPUT_SCHEMA: &str = include_str!("../fixtures/semconv-genai/gen-ai-input-messages.json");
const OUTPUT_SCHEMA: &str = include_str!("../fixtures/semconv-genai/gen-ai-output-messages.json");
const SYSTEM_SCHEMA: &str =
    include_str!("../fixtures/semconv-genai/gen-ai-system-instructions.json");
const TOOLS_SCHEMA: &str = include_str!("../fixtures/semconv-genai/gen-ai-tool-definitions.json");
const ARGUMENTS_SCHEMA: &str =
    include_str!("../fixtures/semconv-genai/gen-ai-tool-call-arguments.json");
const RESULT_SCHEMA: &str = include_str!("../fixtures/semconv-genai/gen-ai-tool-call-result.json");

const SCHEMAS: [(ShrinkPolicy, &str); 5] = [
    (ShrinkPolicy::InputMessages, INPUT_SCHEMA),
    (ShrinkPolicy::OutputMessages, OUTPUT_SCHEMA),
    (ShrinkPolicy::SystemInstructions, SYSTEM_SCHEMA),
    (ShrinkPolicy::ToolDefinitions, TOOLS_SCHEMA),
    (ShrinkPolicy::ToolValue, ARGUMENTS_SCHEMA),
];

fn schema_for(policy: ShrinkPolicy) -> &'static str {
    SCHEMAS
        .iter()
        .find(|(candidate, _)| *candidate == policy)
        .map(|(_, schema)| *schema)
        .expect("every policy has a schema")
}

fn schema_errors(schema: &str, instance: &Value) -> Vec<String> {
    let schema: Value = serde_json::from_str(schema).expect("schema json");
    let validator = jsonschema::validator_for(&schema).expect("compile schema");
    validator
        .iter_errors(instance)
        .map(|error| error.to_string())
        .collect()
}

fn assert_valid(schema: &str, instance: &Value) {
    let errors = schema_errors(schema, instance);
    assert!(errors.is_empty(), "schema errors: {errors:?}");
}

/// Shrink `value`, checking the cap, that the result parses and that both
/// the input and the result validate against the attribute's schema.
fn shrink_checked(value: &Value, policy: ShrinkPolicy, max_bytes: usize) -> (Shrunk, Value) {
    assert_valid(schema_for(policy), value);
    let shrunk = shrink(value.clone(), policy, max_bytes);
    assert!(
        shrunk.json.len() <= max_bytes,
        "{} bytes > cap {max_bytes}",
        shrunk.json.len()
    );
    let parsed: Value = serde_json::from_str(&shrunk.json).expect("shrunk json parses");
    assert_valid(schema_for(policy), &parsed);
    (shrunk, parsed)
}

fn text(content: &str) -> Value {
    json!({"type": "text", "content": content})
}

fn message(role: &str, parts: Vec<Value>) -> Value {
    json!({"role": role, "parts": parts})
}

fn filler(len: usize, seed: usize) -> String {
    (0..len)
        .map(|i| char::from(b'a' + ((i + seed) % 26) as u8))
        .collect()
}

/// Splits a cut string into its kept prefix and the bytes it says it removed.
fn split_marker(text: &str) -> Option<(&str, usize)> {
    let (kept, rest) = text.rsplit_once("…[truncated ")?;
    let removed = rest.strip_suffix(" bytes]")?.parse().ok()?;
    Some((kept, removed))
}

fn assert_cut_from(cut: &str, original: &str) {
    let (kept, removed) = split_marker(cut).unwrap_or_else(|| panic!("no marker in {cut:.80}"));
    assert!(original.starts_with(kept), "kept text isn't a prefix");
    assert_eq!(kept.len() + removed, original.len(), "removed count");
    assert!(kept.len() >= TRUNCATION_FLOOR_BYTES, "cut below the floor");
}

/// The identity fields of a message and its parts, serialized, so
/// comparisons are byte for byte.
fn identity(message: &Value) -> (String, Vec<String>) {
    let field = |value: &Value, key: &str| value.get(key).map(Value::to_string).unwrap_or_default();
    let parts = message
        .get("parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .map(|part| {
                    ["type", "id", "name", "mime_type", "modality"]
                        .map(|key| field(part, key))
                        .join("|")
                })
                .collect()
        })
        .unwrap_or_default();
    (
        format!("{}|{}", field(message, "role"), field(message, "name")),
        parts,
    )
}

#[test]
fn the_schemas_reject_wrong_shapes() {
    let bad_part = json!([{"role": "user", "parts": [{"type": "text", "content": 5}]}]);
    assert!(!schema_errors(INPUT_SCHEMA, &bad_part).is_empty());
    assert!(!schema_errors(OUTPUT_SCHEMA, &json!({"role": "assistant"})).is_empty());
    assert!(!schema_errors(SYSTEM_SCHEMA, &json!([{"content": "no type"}])).is_empty());
    let bad_parameters = json!([{"type": "function", "name": "f", "parameters": {"type": 5}}]);
    assert!(!schema_errors(TOOLS_SCHEMA, &bad_parameters).is_empty());
    assert!(!schema_errors(ARGUMENTS_SCHEMA, &json!("a string")).is_empty());
}

#[test]
fn small_values_pass_through_untouched() {
    let cases = [
        (
            ShrinkPolicy::InputMessages,
            json!([message("user", vec![text("hi \"there\" ✓")])]),
        ),
        (
            ShrinkPolicy::OutputMessages,
            json!([message("assistant", vec![text("ok")])]),
        ),
        (ShrinkPolicy::SystemInstructions, json!([text("be brief")])),
        (
            ShrinkPolicy::ToolDefinitions,
            json!([{"type": "function", "name": "f", "description": "d", "parameters": {"type": "object"}}]),
        ),
        (ShrinkPolicy::ToolValue, json!({"command": "ls"})),
    ];
    for (policy, value) in cases {
        let (shrunk, _) = shrink_checked(&value, policy, 1024);
        assert_eq!(shrunk.json, value.to_string());
        assert!(!shrunk.truncated);
        assert_eq!(shrunk.omitted, 0);
    }
}

#[test]
fn one_huge_string_is_cut_to_fit() {
    let big = filler(200 * 1024, 0);
    let value = json!([message("user", vec![text(&big)])]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::InputMessages, 65_536);
    assert!(shrunk.truncated);
    assert_eq!(shrunk.omitted, 0);
    // The budget is used, not wasted.
    assert!(shrunk.json.len() > 65_536 - 64, "{}", shrunk.json.len());
    assert_cut_from(parsed[0]["parts"][0]["content"].as_str().unwrap(), &big);
    assert_eq!(identity(&parsed[0]), identity(&value[0]));
}

#[test]
fn many_medium_strings_share_one_budget() {
    let originals: Vec<String> = (0..40).map(|i| filler(4000, i)).collect();
    let parts = originals.iter().map(|s| text(s)).collect();
    let value = json!([message("user", parts)]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::InputMessages, 20_000);
    assert!(shrunk.truncated);
    assert_eq!(shrunk.omitted, 0);
    let parts = parsed[0]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 40);
    let kept: Vec<usize> = parts
        .iter()
        .zip(&originals)
        .map(|(part, original)| {
            let cut = part["content"].as_str().unwrap();
            assert_cut_from(cut, original);
            split_marker(cut).unwrap().0.len()
        })
        .collect();
    assert!(
        kept.iter().all(|&len| len == kept[0]),
        "uneven cuts: {kept:?}"
    );
}

#[test]
fn nested_tool_arguments_keep_their_structure() {
    let big = filler(30_000, 3);
    let value = json!([
        message("user", vec![text("write it")]),
        message(
            "assistant",
            vec![json!({
                "type": "tool_call",
                "id": "call_1",
                "name": "write_file",
                "arguments": {"path": "/tmp/x", "options": {"mode": "w", "chunks": [{"data": big}, {"data": big, "n": 2}]}},
            })]
        ),
        message(
            "tool",
            vec![json!({
                "type": "tool_call_response",
                "id": "call_1",
                "response": {"ok": true, "output": big},
            })]
        ),
    ]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::InputMessages, 8192);
    assert!(shrunk.truncated);
    assert_eq!(shrunk.omitted, 0);
    for (before, after) in value
        .as_array()
        .unwrap()
        .iter()
        .zip(parsed.as_array().unwrap())
    {
        assert_eq!(identity(after), identity(before));
    }
    let arguments = &parsed[1]["parts"][0]["arguments"];
    assert_eq!(arguments["path"], "/tmp/x");
    assert_eq!(arguments["options"]["mode"], "w");
    assert_eq!(arguments["options"]["chunks"][1]["n"], 2);
    assert_cut_from(
        arguments["options"]["chunks"][0]["data"].as_str().unwrap(),
        &big,
    );
    assert_cut_from(
        parsed[2]["parts"][0]["response"]["output"]
            .as_str()
            .unwrap(),
        &big,
    );
    assert_eq!(parsed[2]["parts"][0]["response"]["ok"], true);
}

#[test]
fn escaped_and_multibyte_text_is_cut_on_character_boundaries() {
    let unit = "a\"\\\n😀é中\u{1}\t</>";
    let tricky = unit.repeat(400);
    for max_bytes in 1024..1124 {
        let value = json!([message("user", vec![text(&tricky)])]);
        let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::InputMessages, max_bytes);
        assert!(shrunk.truncated);
        assert!(
            shrunk.json.len() + 32 > max_bytes,
            "{max_bytes}: {}",
            shrunk.json.len()
        );
        assert_cut_from(parsed[0]["parts"][0]["content"].as_str().unwrap(), &tricky);

        let tool = shrink(
            Value::String(tricky.clone()),
            ShrinkPolicy::ToolValue,
            max_bytes,
        );
        assert!(tool.json.len() <= max_bytes);
        let parsed: Value = serde_json::from_str(&tool.json).unwrap();
        assert_cut_from(parsed.as_str().unwrap(), &tricky);
    }
}

/// `count` rounds of user prompt, assistant tool call, tool response and
/// assistant reply.
fn long_history(rounds: usize) -> Value {
    let mut messages = Vec::new();
    for i in 0..rounds {
        let id = format!("call_{i}");
        messages.push(message("user", vec![text(&filler(600, i))]));
        messages.push(message(
            "assistant",
            vec![
                text(&filler(400, i + 1)),
                json!({"type": "tool_call", "id": id, "name": "fs_read", "arguments": {"path": filler(700, i)}}),
                json!({"type": "tool_call", "id": format!("{id}b"), "name": "fs_read", "arguments": {"path": "b"}}),
            ],
        ));
        messages.push(message(
            "tool",
            vec![json!({"type": "tool_call_response", "id": id, "response": filler(900, i)})],
        ));
        messages.push(message(
            "tool",
            vec![json!({"type": "tool_call_response", "id": format!("{id}b"), "response": "ok"})],
        ));
        messages.push(message("assistant", vec![text(&filler(500, i + 2))]));
    }
    Value::Array(messages)
}

fn ids_of(messages: &[Value], part_type: &str) -> Vec<String> {
    messages
        .iter()
        .flat_map(|m| m["parts"].as_array().unwrap().iter())
        .filter(|part| part["type"] == part_type)
        .map(|part| part["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn long_histories_drop_the_oldest_messages_and_keep_tool_pairs() {
    let value = long_history(40);
    let original = value.as_array().unwrap();
    for max_bytes in [4096, 5000, 6001, 8192, 9999, 12_345, 20_000] {
        let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::InputMessages, max_bytes);
        let kept = parsed.as_array().unwrap();
        assert!(shrunk.truncated);
        assert!(!kept.is_empty(), "{max_bytes}: nothing kept");
        assert_eq!(
            shrunk.omitted as usize,
            original.len() - kept.len(),
            "{max_bytes}"
        );
        assert_ne!(
            kept[0]["role"], "tool",
            "{max_bytes}: orphaned tool response"
        );
        assert_eq!(
            ids_of(kept, "tool_call"),
            ids_of(kept, "tool_call_response"),
            "{max_bytes}"
        );
        // The kept messages are the newest ones, in order.
        let suffix = &original[original.len() - kept.len()..];
        for (before, after) in suffix.iter().zip(kept) {
            assert_eq!(identity(after), identity(before), "{max_bytes}");
        }
    }
}

#[test]
fn many_tool_definitions_drop_trailing_ones() {
    let definitions: Vec<Value> = (0..300)
        .map(|i| {
            json!({
                "type": "function",
                "name": format!("tool_{i}"),
                "description": filler(500, i),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "type": {"type": "string", "description": filler(400, i + 1)},
                        "path": {"type": "string", "pattern": "^/.*$"},
                    },
                    "required": ["path"],
                },
            })
        })
        .collect();
    let value = Value::Array(definitions);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::ToolDefinitions, 16_384);
    let kept = parsed.as_array().unwrap();
    assert!(shrunk.truncated);
    assert!(!kept.is_empty());
    assert_eq!(shrunk.omitted as usize, 300 - kept.len());
    for (i, definition) in kept.iter().enumerate() {
        assert_eq!(definition["name"], format!("tool_{i}"));
        assert_eq!(definition["type"], "function");
        assert_eq!(definition["parameters"]["required"], json!(["path"]));
        assert_eq!(
            definition["parameters"]["properties"]["path"]["pattern"],
            "^/.*$"
        );
        assert_eq!(
            definition["parameters"]["properties"]["type"]["type"],
            "string"
        );
    }
}

/// Shrinks `[definition(literal)]` for `ToolDefinitions` at a 2048-byte cap.
/// The cap leaves each string a budget of about 1200 bytes when the
/// definition holds the description and one literal, and about 600 when it
/// holds two, so a `small` literal above that is cut unless its keyword is
/// preserved. Literals of 2000 bytes can't fit beside even a minimal
/// description.
fn assert_literals_preserved(
    small: usize,
    definition: impl Fn(usize) -> Value,
    literals: impl Fn(&Value) -> Value,
) {
    let small = definition(small);
    let (shrunk, parsed) =
        shrink_checked(&json!([small.clone()]), ShrinkPolicy::ToolDefinitions, 2048);
    assert!(shrunk.truncated);
    assert_eq!(literals(&parsed[0]), literals(&small));
    assert!(parsed[0]["description"].as_str().unwrap().len() < 5000);

    let (shrunk, parsed) = shrink_checked(
        &json!([definition(2000)]),
        ShrinkPolicy::ToolDefinitions,
        2048,
    );
    assert!(shrunk.truncated);
    assert_eq!(parsed, json!([]));
    assert_eq!(shrunk.omitted, 1);
}

fn definition_with(property: Value) -> Value {
    json!({
        "type": "function",
        "name": "pick",
        "description": filler(5000, 0),
        "parameters": {"type": "object", "properties": {"mode": property}},
    })
}

/// `enum` literals are never cut: two long values cut to the same prefix
/// would be duplicates. The description is cut instead, and a definition
/// whose literals alone don't fit is omitted.
#[test]
fn tool_definition_enum_literals_are_never_cut() {
    assert_literals_preserved(
        700,
        |literal| {
            definition_with(json!({
                "type": "string",
                "enum": [format!("{}x", "a".repeat(literal)), format!("{}y", "a".repeat(literal))],
            }))
        },
        |definition| definition["parameters"]["properties"]["mode"]["enum"].clone(),
    );
}

#[test]
fn tool_definition_const_literals_are_never_cut() {
    assert_literals_preserved(
        1300,
        |literal| definition_with(json!({"const": "c".repeat(literal)})),
        |definition| definition["parameters"]["properties"]["mode"]["const"].clone(),
    );
}

/// An object or array `const`/`enum` entry is a literal too: its strings
/// stay whole.
#[test]
fn tool_definition_structured_literals_are_never_cut() {
    assert_literals_preserved(
        700,
        |literal| {
            definition_with(json!({
                "const": {"note": "n".repeat(literal), "list": ["l".repeat(literal)]},
            }))
        },
        |definition| definition["parameters"]["properties"]["mode"]["const"].clone(),
    );
    assert_literals_preserved(
        700,
        |literal| {
            definition_with(json!({
                "enum": [{"note": "n".repeat(literal)}, ["l".repeat(literal)]],
            }))
        },
        |definition| definition["parameters"]["properties"]["mode"]["enum"].clone(),
    );
}

/// `[definition]` with `parameters` extended by `extra`, shrunk at 2048 bytes.
fn shrink_parameters(extra: Value) -> Value {
    let mut parameters = json!({"type": "object"});
    parameters.as_object_mut().unwrap().extend(
        extra
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    let value = json!([{
        "type": "function",
        "name": "pick",
        "description": "short",
        "parameters": parameters,
    }]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::ToolDefinitions, 2048);
    assert!(shrunk.truncated);
    parsed[0]["parameters"].clone()
}

/// Entries named like a keyword are schemas in every name-to-schema map.
#[test]
fn tool_definition_keyword_named_entries_in_schema_maps_are_shortened() {
    for map in [
        "$defs",
        "definitions",
        "patternProperties",
        "dependentSchemas",
    ] {
        let parameters = shrink_parameters(json!({
            map: {
                "enum": {"type": "string", "description": filler(5000, 1)},
                "const": {"type": "string", "description": filler(5000, 2)},
                "type": {"type": "string", "description": filler(5000, 3)},
            },
        }));
        for name in ["enum", "const", "type"] {
            let entry = &parameters[map][name];
            assert!(
                entry["description"].as_str().unwrap().len() < 5000,
                "{map}.{name} description not cut"
            );
            assert_eq!(entry["type"], "string");
        }
    }
}

/// Draft-07 `dependencies` holds schemas, which are visited, and arrays of
/// property names, which are left alone.
#[test]
fn tool_definition_dependencies_visit_schemas_and_skip_name_lists() {
    let names = vec!["n".repeat(1100)];
    let parameters = shrink_parameters(json!({
        "dependencies": {
            "a": {"properties": {"x": {"type": "string", "description": filler(5000, 1)}}},
            "b": names,
        },
    }));
    let dependencies = &parameters["dependencies"];
    let description = dependencies["a"]["properties"]["x"]["description"]
        .as_str()
        .unwrap();
    assert!(description.len() < 5000);
    assert_eq!(dependencies["b"], json!(names));
}

/// A property *named* `enum` or `const` is a schema, not a literal, so its
/// description is shortened like any other.
#[test]
fn tool_definition_properties_named_like_literal_keywords_are_shortened() {
    let value = json!([{
        "type": "function",
        "name": "pick",
        "description": "short",
        "parameters": {
            "type": "object",
            "properties": {
                "enum": {"type": "string", "description": filler(5000, 1)},
                "const": {"type": "string", "description": filler(5000, 2)},
            },
        },
    }]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::ToolDefinitions, 2048);
    assert!(shrunk.truncated);
    let properties = &parsed[0]["parameters"]["properties"];
    for name in ["enum", "const"] {
        let description = properties[name]["description"].as_str().unwrap();
        assert!(description.len() < 5000, "{name} description not cut");
        assert_eq!(properties[name]["type"], "string");
    }
}

#[test]
fn system_instructions_drop_trailing_parts() {
    let value = Value::Array((0..100).map(|i| text(&filler(1000, i))).collect());
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::SystemInstructions, 8192);
    let kept = parsed.as_array().unwrap();
    assert!(shrunk.truncated);
    assert_eq!(shrunk.omitted as usize, 100 - kept.len());
    for (i, part) in kept.iter().enumerate() {
        assert_cut_from(part["content"].as_str().unwrap(), &filler(1000, i));
    }
}

#[test]
fn output_messages_drop_trailing_parts() {
    let mut parts = vec![
        json!({"type": "reasoning", "content": filler(5000, 0)}),
        text(&filler(5000, 1)),
    ];
    parts.extend((0..200).map(|i| {
        json!({"type": "tool_call", "id": format!("call_{i}"), "name": "bash_exec", "arguments": {"command": filler(800, i)}})
    }));
    let value = json!([message("assistant", parts)]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::OutputMessages, 4096);
    let kept = parsed[0]["parts"].as_array().unwrap();
    assert!(shrunk.truncated);
    assert_eq!(shrunk.omitted as usize, 202 - kept.len());
    assert_eq!(parsed[0]["role"], "assistant");
    let (role, kept_ids) = identity(&parsed[0]);
    let (original_role, original_ids) = identity(&value[0]);
    assert_eq!(role, original_role);
    assert_eq!(kept_ids[..], original_ids[..kept_ids.len()]);
}

#[test]
fn many_tiny_fields() {
    // A tool value with nothing long enough to cut is replaced whole.
    let fields: serde_json::Map<String, Value> =
        (0..20_000).map(|i| (format!("k{i}"), json!("v"))).collect();
    let value = Value::Object(fields);
    let original_len = serialized_len(&value);
    let shrunk = shrink(value, ShrinkPolicy::ToolValue, 4096);
    assert_eq!(
        shrunk.json,
        Value::String(omitted_placeholder(original_len)).to_string()
    );
    assert!(shrunk.truncated);
    assert_eq!(shrunk.omitted, 0);

    // Messages and parts are dropped instead.
    let messages = Value::Array(
        (0..5000)
            .map(|i| message("user", vec![text(&format!("hi {i}"))]))
            .collect(),
    );
    let (shrunk, parsed) = shrink_checked(&messages, ShrinkPolicy::InputMessages, 2048);
    let kept = parsed.as_array().unwrap();
    assert_eq!(shrunk.omitted as usize, 5000 - kept.len());
    assert_eq!(kept.last().unwrap()["parts"][0]["content"], "hi 4999");

    let reply = json!([message(
        "assistant",
        (0..5000).map(|i| text(&format!("p{i}"))).collect()
    )]);
    let (shrunk, parsed) = shrink_checked(&reply, ShrinkPolicy::OutputMessages, 2048);
    let kept = parsed[0]["parts"].as_array().unwrap();
    assert_eq!(shrunk.omitted as usize, 5000 - kept.len());
    assert_eq!(kept[0]["content"], "p0");
    // The arithmetic leaves no more than one small part of slack.
    assert!(shrunk.json.len() + 32 > 2048, "{}", shrunk.json.len());
}

#[test]
fn object_tool_values_have_their_strings_cut() {
    let big = filler(100_000, 7);
    let arguments = json!({"command": big, "timeout_secs": 30, "env": {"A": "1"}});
    let (shrunk, parsed) = shrink_checked(&arguments, ShrinkPolicy::ToolValue, 4096);
    assert!(shrunk.truncated);
    assert_eq!(parsed["timeout_secs"], 30);
    assert_eq!(parsed["env"], json!({"A": "1"}));
    assert_cut_from(parsed["command"].as_str().unwrap(), &big);

    let result = json!({"is_error": true, "error": big, "partial_result": {"stdout": big}});
    assert_valid(RESULT_SCHEMA, &result);
    let shrunk = shrink(result, ShrinkPolicy::ToolValue, 4096);
    let parsed: Value = serde_json::from_str(&shrunk.json).unwrap();
    assert!(shrunk.json.len() <= 4096);
    assert_valid(RESULT_SCHEMA, &parsed);
    assert_eq!(parsed["is_error"], true);
}

#[test]
fn strings_at_the_floor_are_left_alone_and_never_cut_shorter() {
    // 300-byte strings can lose only a few bytes before reaching the floor,
    // so parts are dropped instead of cutting them shorter.
    let value = json!([message(
        "assistant",
        (0..200).map(|i| text(&filler(300, i))).collect()
    )]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::OutputMessages, 4096);
    assert!(shrunk.omitted > 0);
    for part in parsed[0]["parts"].as_array().unwrap() {
        let content = part["content"].as_str().unwrap();
        if let Some((kept, _)) = split_marker(content) {
            assert!(kept.len() >= TRUNCATION_FLOOR_BYTES);
        }
    }
    // Strings no longer than the floor are never touched: the oversized
    // message is dropped whole, and the small one after it survives as is.
    let short = filler(TRUNCATION_FLOOR_BYTES, 0);
    let small = message("user", vec![text(&short)]);
    let value = json!([
        message("user", (0..50).map(|_| text(&short)).collect()),
        small.clone()
    ]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::InputMessages, 2048);
    assert_eq!(shrunk.omitted, 1);
    assert_eq!(parsed, json!([small]));
    assert_eq!(parsed[0]["parts"][0]["content"], short.as_str());
}

#[test]
fn identity_fields_too_large_for_the_cap_still_fit() {
    let value = json!([{"role": "assistant", "name": filler(5000, 0), "parts": [text("x")]}]);
    let (shrunk, parsed) = shrink_checked(&value, ShrinkPolicy::OutputMessages, 1024);
    assert_eq!(parsed, json!([]));
    assert!(shrunk.truncated);
    assert_eq!(shrunk.omitted, 1);
}
