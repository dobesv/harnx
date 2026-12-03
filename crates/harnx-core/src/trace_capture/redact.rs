//! How tool values are shown on spans, shared by the chat, compaction and
//! tool paths.
//!
//! The `execute_tool` span uses [`redact_tool_value`]; spans that record a
//! model request (`chat`, including compaction's) use [`redact_model_value`].
//! They differ in one thing, which blocks addressed to the user they drop:
//!
//! - The tool span removes every user-only block: any object in an array
//!   whose `annotations.audience` names `"user"` but not `"assistant"`, and
//!   any A2UI resource (`application/a2ui+json`) addressed to the user. Those
//!   are UI content for the client.
//! - A model span shows what the model received. Plain user-audience blocks
//!   stay in the tool output the provider request serializes, so they stay
//!   on the span. Only user-addressed A2UI resources are removed: the engine
//!   moves them into `ToolResult::user_surfaces` before the model sees the
//!   output, so one still found in an output was not meant for the model.
//!
//! Neither is a privacy filter. Both then replace inline binary data with
//! `[omitted N bytes]`: MCP `image`/`audio` `data`, any `blob` or `base64`
//! string field, the `content` or `data` string of an object whose
//! `encoding` is `base64` (the `attachment_create` argument shape), and the
//! payload of every `data:` URI inside any string or object key, whatever
//! the scheme's case (see [`super::find_data_uris`]).
//!
//! Two known gaps: a percent-encoded URI (`data%3Aimage%2Fpng...`, as it
//! appears inside another URL's query) is not found, since nothing is
//! percent-decoded; and base64 that is in none of those fields and not in a
//! `data:` URI, for example raw base64 in an MCP `text` block or in `_meta`,
//! is not recognized.
//!
//! A string holding a JSON object or array (tool arguments a provider
//! returned as text) is parsed and redacted the same way, then serialized
//! back to a string; it is kept as written when the parsed value had
//! nothing to remove or replace. Its `data:` URIs are searched for in the
//! parsed strings and keys, where no JSON quoting can sit between a URI's
//! scheme and its comma. A JSON string with a duplicate object key is
//! replaced whole: serde keeps only one of the values, so the parsed copy
//! can't vouch for the other. Every other string is searched as text, and
//! that includes text that looks like JSON but doesn't parse (truncated, or
//! nested deeper than serde's recursion limit): there a URI's metadata can
//! run across a closing quote to the next comma, so text after the URI can
//! be replaced, and a URI whose comma is written as an escape (`\u002c`)
//! isn't found. A JSON string nested inside another value is parsed and
//! redacted the same way as a root string, so a `blob` field or a scheme
//! written with a JSON escape (`data\u003a...`) inside it is found. The walk itself is [`walk_data_uris`], which the compaction
//! summarizer runs with its own placeholders.
//!
//! Credential-tool exclusion ([`super::TraceContentCapture::is_excluded_tool`])
//! applies before any of this: an excluded tool's values are replaced whole.

mod audience;
mod binary;
mod embedded;
mod unique_keys;
mod uri_payloads;

use serde_json::Value;

pub use audience::{has_user_only_blocks, is_user_only_block};
use audience::{is_user_a2ui_resource, strip_blocks};
use binary::replace_binary;
pub use binary::{
    split_data_uri, walk_data_uri_string, walk_data_uri_text, walk_data_uris, DataUriRules,
};
use embedded::{
    embedded_json, parse_embedded, redact_ambiguous_json, redact_embedded_json, Embedded,
};
pub use uri_payloads::{redact_data_uris, redact_url_data_uris};

use super::serialized_len;

/// Which span a value is redacted for; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// The `execute_tool` span: every user-only block is removed.
    Tool,
    /// A span recording a model request: only user-addressed A2UI resources
    /// are removed.
    Model,
}

/// A tool value ready for a span, with the size it reports.
#[derive(Debug, Clone, PartialEq)]
pub struct Redacted {
    /// The value without the blocks its span leaves out (every user-only
    /// block for [`redact_tool_value`], user-addressed A2UI resources for
    /// [`redact_model_value`]) and with inline binary data replaced by
    /// placeholders.
    pub value: Value,
    /// Serialized size after those blocks were removed but before any
    /// placeholder, which is what `harnx.<attr>.bytes` reports. Content the
    /// span never carries isn't counted.
    pub original_bytes: usize,
}

/// Prepare a tool's arguments or result for the `execute_tool` span: every
/// user-only block is removed and inline binary data replaced. See the
/// module docs.
pub fn redact_tool_value(value: &Value) -> Redacted {
    redact(value, View::Tool)
}

/// Prepare a tool's arguments or result for a span recording a model
/// request: the value as the model received it, with user-addressed A2UI
/// resources removed and inline binary data replaced. See the module docs.
pub fn redact_model_value(value: &Value) -> Redacted {
    redact(value, View::Model)
}

/// Serialized size of `value` once user-only blocks are removed: what the
/// `execute_tool` span's `harnx.<attr>.bytes` reports for a value replaced
/// whole, such as an excluded tool's. UI content isn't counted because the
/// span never carries it.
pub fn visible_len(value: &Value) -> usize {
    redact_tool_value(value).original_bytes
}

/// Like [`visible_len`], for a span recording a model request: only what the
/// model received is counted.
pub fn model_visible_len(value: &Value) -> usize {
    redact_model_value(value).original_bytes
}

fn redact(value: &Value, view: View) -> Redacted {
    match embedded_json(value) {
        Some(Embedded::Json(parsed)) => return redact_embedded_json(value, parsed, view),
        Some(Embedded::Ambiguous(parsed)) => return redact_ambiguous_json(value, parsed, view),
        None => {}
    }
    if let Value::String(text) = value {
        // `embedded_json` found no JSON in it; don't parse it again.
        return Redacted {
            value: Value::String(redact_data_uris(text).into_owned()),
            original_bytes: serialized_len(value),
        };
    }
    let mut value = value.clone();
    strip_hidden(&mut value, view);
    let original_bytes = serialized_len(&value);
    replace_binary(&mut value);
    Redacted {
        value,
        original_bytes,
    }
}

/// Remove the blocks `view` doesn't show from every array, at any depth.
/// The tool view also removes them from JSON held in nested strings.
fn strip_hidden(value: &mut Value, view: View) {
    match view {
        View::Tool => {
            strip_blocks(value, is_user_only_block);
            strip_user_only_in_strings(value);
        }
        View::Model => strip_blocks(value, is_user_a2ui_resource),
    }
}

/// Remove user-only blocks held as array entries (see [`strip_blocks`])
/// from the JSON object or array each string in `value` holds, at any depth, and serialize a string again when that
/// removed something. Returns whether anything changed. A string whose JSON
/// repeats a key is left for [`replace_binary`], which replaces it whole.
// qual:allow(iosp) — recursive walk that parses, strips and re-serializes each string.
fn strip_user_only_in_strings(value: &mut Value) -> bool {
    match value {
        Value::String(text) => {
            let Some(Embedded::Json(mut parsed)) = parse_embedded(text) else {
                return false;
            };
            let mut changed = has_user_only_blocks(&parsed);
            strip_blocks(&mut parsed, is_user_only_block);
            changed |= strip_user_only_in_strings(&mut parsed);
            if changed {
                *text = parsed.to_string();
            }
            changed
        }
        Value::Array(items) => items.iter_mut().fold(false, |changed, item| {
            strip_user_only_in_strings(item) | changed
        }),
        Value::Object(map) => map.values_mut().fold(false, |changed, item| {
            strip_user_only_in_strings(item) | changed
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::omitted_placeholder;
    use super::audience::A2UI_MIME_TYPE;
    use super::*;
    use serde_json::json;
    use std::borrow::Cow;

    #[test]
    fn data_uri_scheme_matches_in_any_case() {
        assert_eq!(
            split_data_uri("DATA:image/png;base64,AAAA"),
            Some((Some("image/png"), "AAAA"))
        );
        assert_eq!(split_data_uri("DaTa:,x"), Some((None, "x")));
        assert_eq!(split_data_uri("https://x/data:a,b"), None);
        assert_eq!(split_data_uri("dat"), None);
        assert_eq!(split_data_uri("dataé"), None);
    }

    #[test]
    fn embedded_data_uris_are_replaced_in_any_case() {
        let text = "see DATA:image/png;Base64,iVBORw0KGgo= and data:text/plain,hi";
        assert_eq!(
            redact_data_uris(text),
            "see DATA:image/png;Base64,[omitted 12 bytes] and data:text/plain,[omitted 2 bytes]"
        );
        assert!(matches!(redact_data_uris("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn user_only_blocks_are_removed_at_any_depth() {
        let value = json!({"content": [
            {"type": "text", "text": "both", "annotations": {"audience": ["user", "assistant"]}},
            {"type": "text", "text": "secret", "annotations": {"audience": ["user"]}},
            {"nested": [{"type": "text", "text": "secret", "annotations": {"audience": ["user"]}}]},
            {"type": "resource", "resource": {"mimeType": A2UI_MIME_TYPE, "text": "secret"},
             "annotations": {"audience": ["user", "assistant"]}},
        ]});
        let redacted = redact_tool_value(&value);
        assert!(has_user_only_blocks(&value));
        assert!(!has_user_only_blocks(&redacted.value));
        assert!(!redacted.value.to_string().contains("secret"));
        assert_eq!(redacted.value["content"][0]["text"], "both");
        assert_eq!(redacted.original_bytes, serialized_len(&redacted.value));
    }

    #[test]
    fn binary_fields_become_placeholders() {
        let value = json!({
            "content": "QUJD",
            "encoding": "BASE64",
            "parts": [{"name": "f", "base64": "QUJDRA=="}],
            "blocks": [
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "text", "data": "kept"},
                {"type": "resource", "resource": {"blob": "BBBB"}},
            ],
        });
        let redacted = redact_tool_value(&value);
        assert_eq!(redacted.value["content"], "[omitted 4 bytes]");
        assert_eq!(redacted.value["parts"][0]["base64"], "[omitted 8 bytes]");
        assert_eq!(redacted.value["blocks"][0]["data"], "[omitted 4 bytes]");
        assert_eq!(redacted.value["blocks"][1]["data"], "kept");
        assert_eq!(
            redacted.value["blocks"][2]["resource"]["blob"],
            "[omitted 4 bytes]"
        );
        assert_eq!(redacted.original_bytes, serialized_len(&value));
    }

    #[test]
    fn percent_encoded_data_uri_payloads_are_replaced() {
        // The sentinel follows an escape, so a matcher that stopped at `%`
        // would leave it on the span.
        let payload = "AA%2BSENTINEL%2Fafter%3D%3d";
        let text = format!("url=data:image/png;base64,{payload}&next=1");
        let redacted = redact_data_uris(&text);
        assert_eq!(
            redacted,
            format!(
                "url=data:image/png;base64,[omitted {} bytes]&next=1",
                payload.len()
            )
        );
        assert!(!redacted.contains("SENTINEL"), "{redacted}");
        assert!(!redacted.contains("%2B") && !redacted.contains("%3D"));
    }

    #[test]
    fn escaped_data_uris_are_a_known_gap() {
        // Nothing is percent-decoded, so an escaped scheme is not a URI.
        let text = "next=data%3Aimage%2Fpng%3Bbase64%2CQUJD&x=1";
        assert!(matches!(redact_data_uris(text), Cow::Borrowed(_)));
    }

    #[test]
    fn an_escaped_comma_in_the_metadata_does_not_end_it() {
        let text = "data:image/png;name=a%2Cb;base64,U0VDUkVU&x=1";
        assert_eq!(
            redact_data_uris(text),
            "data:image/png;name=a%2Cb;base64,[omitted 8 bytes]&x=1"
        );
    }

    /// `data:` URIs whose parameters hold an apostrophe, a quoted value or
    /// backslashes. The payload is `SECRETquote` in base64.
    const QUOTED_PARAMETER_URIS: [&str; 3] = [
        "data:image/png;name=O'Brien.png;base64,U0VDUkVUcXVvdGU=",
        "data:text/plain;charset=\"utf-8\",U0VDUkVUcXVvdGU=",
        "data:image/png;name=C:\\dir\\a.png;base64,U0VDUkVUcXVvdGU=",
    ];

    /// Each URI as a plain value and key, inside a string of JSON (where its
    /// quotes and backslashes are escaped), and inside a string of JSON
    /// nested in a value. Every payload goes, and strings of JSON still
    /// hold JSON.
    #[test]
    fn quoted_parameters_never_hide_a_payload() {
        for uri in QUOTED_PARAMETER_URIS {
            let mut plain = serde_json::Map::new();
            plain.insert(uri.to_owned(), json!(uri));
            let plain = Value::Object(plain);
            let embedded = Value::String(json!({"args": {"link": uri}, "list": [uri]}).to_string());
            let nested = json!({"raw": json!({"link": uri}).to_string()});
            for value in [plain, embedded, nested] {
                for redacted in [redact_tool_value(&value), redact_model_value(&value)] {
                    let shown = redacted.value.to_string();
                    assert!(!shown.contains("U0VDUkVU"), "{uri}: {shown}");
                    assert!(shown.contains("[omitted 16 bytes]"), "{uri}: {shown}");
                    let inner = match &redacted.value {
                        Value::String(text) => Some(text.as_str()),
                        other => other.get("raw").and_then(Value::as_str),
                    };
                    if let Some(text) = inner {
                        serde_json::from_str::<Value>(text)
                            .unwrap_or_else(|error| panic!("{error}: {text}"));
                    }
                }
            }
        }
    }

    /// The URI scanner never sees serialized JSON, so a `data:` in one
    /// string can't run across the quotes to a comma in the next.
    #[test]
    fn json_quoting_never_reaches_the_uri_scanner() {
        let text = json!(["data:foo", "x,QUJD"]).to_string();
        let embedded = Value::String(text.clone());
        let nested = json!({"raw": text});
        for value in [embedded, nested] {
            for redacted in [redact_tool_value(&value), redact_model_value(&value)] {
                assert_eq!(redacted.value, value);
            }
        }
    }

    #[test]
    fn an_adjacent_scheme_ends_a_payload() {
        let text = "data:a;base64,QUJD==data:b;base64,SENTINEL%3D%3Ddata:c;base64,REVG";
        assert_eq!(
            redact_data_uris(text),
            "data:a;base64,[omitted 6 bytes]data:b;base64,[omitted 14 bytes]\
             data:c;base64,[omitted 4 bytes]"
        );
    }

    #[test]
    fn json_strings_with_duplicate_keys_are_replaced_whole() {
        let text = r#"{"note": "data:x;base64,SENTINEL", "note": "plain"}"#;
        let value = Value::String(text.into());
        for redacted in [redact_tool_value(&value), redact_model_value(&value)] {
            assert_eq!(
                redacted.value,
                Value::String(omitted_placeholder(text.len()))
            );
            assert_eq!(redacted.original_bytes, serialized_len(&value));
        }
        // Hidden A2UI content isn't counted in the placeholder's size.
        let surface = json!({"type": "resource", "annotations": {"audience": ["user"]},
            "resource": {"mimeType": A2UI_MIME_TYPE, "text": "x".repeat(500)}});
        let text = format!(r#"{{"k": 1, "k": 2, "content": [{surface}]}}"#);
        let value = Value::String(text.clone());
        let shown = r#"{"content":[],"k":2}"#;
        for redacted in [redact_tool_value(&value), redact_model_value(&value)] {
            assert_eq!(
                redacted.value,
                Value::String(omitted_placeholder(shown.len()))
            );
            assert_eq!(
                redacted.original_bytes,
                serialized_len(&Value::String(shown.into()))
            );
        }
        // A plain user-only block is hidden from the tool view only, so the
        // two views size the placeholder differently.
        let summary = json!({"type": "text", "text": "y".repeat(300),
            "annotations": {"audience": ["user"]}});
        let text = format!(r#"{{"k": 1, "k": 2, "content": [{summary}]}}"#);
        let value = Value::String(text.clone());
        let tool_shown = r#"{"content":[],"k":2}"#;
        assert_eq!(
            redact_tool_value(&value).value,
            Value::String(omitted_placeholder(tool_shown.len()))
        );
        assert_eq!(
            redact_model_value(&value).value,
            Value::String(omitted_placeholder(text.len()))
        );
        // Nested objects are checked as well.
        let nested = Value::String(r#"[{"a": {"k": 1, "k": 2}}]"#.into());
        assert!(redact_tool_value(&nested)
            .value
            .as_str()
            .unwrap()
            .starts_with("[omitted"));
        // So is a JSON string inside a value, when it holds a `data:` URI.
        let inner = r#"{"k": "data:x;base64,SENTINEL", "k": "plain"}"#;
        let value = json!({"raw": inner});
        for redacted in [redact_tool_value(&value), redact_model_value(&value)] {
            assert_eq!(
                redacted.value,
                json!({"raw": omitted_placeholder(inner.len())})
            );
        }
    }

    #[test]
    fn data_uris_in_object_keys_are_replaced() {
        let value = json!({"data:image/png;base64,SENTINEL": 1, "plain": 2});
        let redacted = redact_tool_value(&value).value.to_string();
        assert!(!redacted.contains("SENTINEL"), "{redacted}");
        assert!(redacted.contains("data:image/png;base64,[omitted 8 bytes]"));

        let embedded = Value::String(r#"{"data:image/png;base64,SENTINEL": 1}"#.into());
        let redacted = redact_tool_value(&embedded).value;
        assert!(
            !redacted.as_str().unwrap().contains("SENTINEL"),
            "{redacted}"
        );
    }

    /// Keys that differ only in a payload redact alike; each keeps its
    /// value under its own key, distinct from keys left as they were.
    #[test]
    fn keys_that_redact_alike_keep_their_values() {
        let value = json!({
            "data:,itemA": 1,
            "data:,itemB": 2,
            "data:,itemC": 3,
            "data:,[omitted 5 bytes] #2": 4,
        });
        let redacted = redact_tool_value(&value).value;
        let map = redacted.as_object().unwrap();
        assert_eq!(map.len(), 4, "{redacted}");
        assert!(!redacted.to_string().contains("item"), "{redacted}");
        let mut values: Vec<_> = map.values().filter_map(Value::as_i64).collect();
        values.sort_unstable();
        assert_eq!(values, [1, 2, 3, 4]);
        assert_eq!(map["data:,[omitted 5 bytes] #2"], 4);
        for key in map.keys() {
            assert!(key.starts_with("data:,[omitted 5 bytes]"), "{key}");
        }
    }

    #[test]
    fn the_model_view_keeps_plain_user_audience_blocks() {
        let value = json!({"content": [
            {"type": "text", "text": "model text", "annotations": {"audience": ["assistant"]}},
            {"type": "text", "text": "summary", "annotations": {"audience": ["user"]}},
            {"type": "resource", "resource": {"mimeType": A2UI_MIME_TYPE, "text": "surface"},
             "annotations": {"audience": ["user"]}},
            {"type": "image", "data": "QUJD", "annotations": {"audience": ["user"]}},
        ]});
        let model = redact_model_value(&value);
        let shown = model.value.to_string();
        assert!(shown.contains("summary"), "{shown}");
        assert!(!shown.contains("surface"), "{shown}");
        assert_eq!(model.value["content"][2]["data"], "[omitted 4 bytes]");
        assert_eq!(model_visible_len(&value), model.original_bytes);

        let tool = redact_tool_value(&value).value.to_string();
        assert!(
            !tool.contains("summary") && !tool.contains("surface"),
            "{tool}"
        );
        assert!(visible_len(&value) < model_visible_len(&value));
    }

    #[test]
    fn data_and_encoding_shape_counts_the_payload_once() {
        let value = json!({"type": "image", "encoding": "base64", "data": "QUJDRA=="});
        assert_eq!(redact_tool_value(&value).value["data"], "[omitted 8 bytes]");
    }

    #[test]
    fn json_string_arguments_are_parsed_and_redacted() {
        let arguments = json!({"content": "U0VDUkVU", "encoding": "base64"});
        let value = Value::String(arguments.to_string());
        let redacted = redact_tool_value(&value);
        let Value::String(text) = &redacted.value else {
            panic!("string arguments stay a string: {redacted:?}");
        };
        assert!(!text.contains("U0VDUkVU"), "{text}");
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["content"], "[omitted 8 bytes]");
        assert_eq!(redacted.original_bytes, serialized_len(&value));

        // A data URI the parsed value hides behind a JSON escape is still
        // found, in the parsed copy.
        let escaped = Value::String(r#"{"u": "data\u003aimage/png;base64,SENTINEL"}"#.into());
        let shown = redact_tool_value(&escaped).value;
        assert!(!shown.as_str().unwrap().contains("SENTINEL"), "{shown}");

        // Nothing private: the string is kept byte for byte.
        let plain = Value::String("{ \"path\": \"a.txt\" }".into());
        assert_eq!(redact_tool_value(&plain).value, plain);
        // Not JSON: only data URIs are replaced.
        let broken = Value::String("{not json data:x;base64,QUJD".into());
        assert_eq!(
            redact_tool_value(&broken).value,
            "{not json data:x;base64,[omitted 4 bytes]"
        );
    }

    #[test]
    fn json_in_nested_text_is_redacted_like_a_root_string() {
        // MCP text holding JSON with a binary field and no `data:` anywhere.
        let inner = r#"{"blob":"QUJD"}"#;
        let nested = json!({"content": [{"type": "text", "text": inner}]});
        let shown = redact_tool_value(&nested).value;
        let text = shown["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains("QUJD"), "{shown}");
        let root = redact_tool_value(&Value::String(inner.into())).value;
        assert_eq!(text, root.as_str().unwrap());

        // A scheme spelled with a JSON escape in nested JSON is found too.
        let escaped = json!({"text": r#"{"u": "data\u003aimage/png;base64,SENTINEL"}"#});
        let shown = redact_tool_value(&escaped).value;
        assert!(!shown.to_string().contains("SENTINEL"), "{shown}");

        // Nested JSON with nothing to replace is kept byte for byte.
        let plain = json!({"text": "{ \"path\": \"a.txt\" }"});
        assert_eq!(redact_tool_value(&plain).value, plain);
    }

    /// The tool view removes user-only blocks from JSON held in a nested
    /// string as it does from a root string; the model view keeps them.
    #[test]
    fn user_only_blocks_in_nested_json_strings_leave_the_tool_view() {
        let blocks = json!([
            {"type": "text", "text": "model text"},
            {"type": "text", "text": "ui-only", "annotations": {"audience": ["user"]}},
        ])
        .to_string();
        let value = json!({"text": blocks});
        let tool = redact_tool_value(&value);
        let shown = tool.value["text"].as_str().unwrap();
        assert!(!shown.contains("ui-only"), "{shown}");
        assert!(shown.contains("model text"), "{shown}");
        assert_eq!(tool.original_bytes, serialized_len(&tool.value));
        // Deeper strings and the root string agree.
        let deeper = json!({"outer": json!({"inner": blocks}).to_string()});
        let shown = redact_tool_value(&deeper).value.to_string();
        assert!(!shown.contains("ui-only"), "{shown}");
        let root = redact_tool_value(&Value::String(blocks.clone())).value;
        assert_eq!(tool.value["text"], root);

        let model = redact_model_value(&value).value;
        assert_eq!(model, value);
    }

    /// JSON strings held as array entries are searched too.
    #[test]
    fn user_only_blocks_in_json_strings_in_arrays_leave_the_tool_view() {
        let user_only = |text: &str| json!({"type": "text", "text": text, "annotations": {"audience": ["user"]}});
        let blocks =
            json!([{"type": "text", "text": "model text"}, user_only("ui-only")]).to_string();
        let value = json!([blocks, blocks]);
        let shown = redact_tool_value(&value).value;
        for entry in shown.as_array().unwrap() {
            let entry = entry.as_str().unwrap();
            assert!(!entry.contains("ui-only"), "{entry}");
            assert!(entry.contains("model text"), "{entry}");
        }
    }

    /// A string whose JSON holds a user-only block directly and another in
    /// a string inside an array: both leave, wherever the string sits.
    #[test]
    fn direct_and_nested_user_only_blocks_in_one_string_leave_the_tool_view() {
        let user_only = |text: &str| json!({"type": "text", "text": text, "annotations": {"audience": ["user"]}});
        let inner =
            json!([user_only("ui-inner"), {"type": "text", "text": "keep-inner"}]).to_string();
        let outer = json!([
            user_only("ui-direct"),
            {"type": "text", "text": inner},
            {"type": "text", "text": "keep-outer"},
        ])
        .to_string();
        for value in [
            Value::String(outer.clone()),
            json!({"content": [{"type": "text", "text": outer}]}),
        ] {
            let tool = redact_tool_value(&value);
            let shown = tool.value.to_string();
            for hidden in ["ui-inner", "ui-direct"] {
                assert!(!shown.contains(hidden), "{shown}");
            }
            for kept in ["keep-inner", "keep-outer"] {
                assert!(shown.contains(kept), "{shown}");
            }
            assert_eq!(tool.original_bytes, serialized_len(&tool.value));
            assert_eq!(redact_model_value(&value).value, value);
        }
    }

    #[test]
    fn visible_len_leaves_out_user_only_blocks() {
        let shared = json!({"content": [{"type": "text", "text": "ok"}]});
        let mut private = shared.clone();
        private["content"].as_array_mut().unwrap().push(json!({
            "type": "text", "text": "x".repeat(500), "annotations": {"audience": ["user"]}
        }));
        assert_eq!(visible_len(&private), serialized_len(&shared));
    }

    #[test]
    fn utf8_attachment_content_is_kept() {
        let value = json!({"content": "hello", "encoding": "utf-8"});
        assert_eq!(redact_tool_value(&value).value, value);
    }
}
