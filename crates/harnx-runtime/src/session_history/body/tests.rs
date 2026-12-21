//! What a result's body is: the text the tool returned for the model, as
//! the body view numbers it and the compaction transcript sizes it.

use super::text::BodyText;
use super::tool_result_body;
use harnx_core::session::ToolOutput;
use serde_json::{json, Value};

fn result(output: Value) -> ToolOutput {
    ToolOutput {
        id: Some("c1".into()),
        name: "tool".into(),
        output,
        markdown: Some("markdown the user saw".into()),
        content: Vec::new(),
        user_surfaces: Vec::new(),
        switch_agent: None,
        coalesce_key: None,
    }
}

fn body(output: Value) -> String {
    tool_result_body(&result(output))
}

#[test]
fn text_blocks_are_joined_with_newlines() {
    let output = json!({
        "content": [
            {"type": "text", "text": "first\nsecond"},
            {"type": "text", "text": "third"},
        ],
        "structuredContent": {"ignored": true},
        "_meta": {"ignored": true},
    });
    assert_eq!(body(output), "first\nsecond\nthird");
}

#[test]
fn a_non_text_block_becomes_a_marker_line() {
    let output = json!({"content": [
        {"type": "text", "text": "see the chart"},
        {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"},
        {"type": "resource_link", "uri": "cid:media:abc", "name": "chart"},
    ]});
    assert_eq!(
        body(output),
        "see the chart\n[image block omitted]\n[resource_link block omitted: cid:media:abc]"
    );
}

#[test]
fn blocks_only_for_the_user_are_left_out() {
    let output = json!({"content": [
        {"type": "text", "text": "for the model", "annotations": {"audience": ["assistant"]}},
        {"type": "text", "text": "for the user", "annotations": {"audience": ["user"]}},
        {"type": "text", "text": "for both", "annotations": {"audience": ["user", "assistant"]}},
    ]});
    assert_eq!(body(output), "for the model\nfor both");
}

#[test]
fn structured_content_is_the_body_when_no_text_reached_the_model() {
    let expected = "{\n  \"rows\": [\n    1,\n    2\n  ]\n}";
    let output = json!({"content": [], "structuredContent": {"rows": [1, 2]}});
    assert_eq!(body(output), expected);
    // Text the model never saw doesn't count as text.
    let output = json!({
        "content": [{"type": "text", "text": "x", "annotations": {"audience": ["user"]}}],
        "structuredContent": {"rows": [1, 2]},
    });
    assert_eq!(body(output), expected);
}

#[test]
fn bare_json_and_strings_are_their_own_body() {
    assert_eq!(body(json!({"exit": 0})), "{\n  \"exit\": 0\n}");
    assert_eq!(body(json!("plain\ntext")), "plain\ntext");
    assert_eq!(body(json!([1])), "[\n  1\n]");
    assert_eq!(body(Value::Null), "");
}

#[test]
fn meta_is_excluded_from_json_fallbacks() {
    assert_eq!(
        body(json!({"_meta": {"private": true}, "result": "visible"})),
        "{\n  \"result\": \"visible\"\n}"
    );
    assert_eq!(
        body(json!({"_meta": {"harnx.dev/compaction": "summary"}})),
        ""
    );
}

#[test]
fn a_non_array_content_is_not_an_envelope() {
    // Not an MCP envelope, so the whole output is the body, still without
    // `_meta`, rather than the empty marker list of a `content` array.
    let output = json!({"content": "plain words", "_meta": {"secret": 1}});
    assert_eq!(body(output), "{\n  \"content\": \"plain words\"\n}");
    assert_eq!(
        body(json!({"content": null, "n": 2})),
        "{\n  \"content\": null,\n  \"n\": 2\n}"
    );
}

#[test]
fn an_envelope_without_text_falls_back_to_its_markers() {
    let output = json!({"content": [{"type": "image", "data": "AAAA", "mimeType": "image/png"}]});
    assert_eq!(body(output), "[image block omitted]");
    assert_eq!(body(json!({"content": []})), "");
}

#[test]
fn data_urls_in_json_fallbacks_become_size_markers() {
    let output = json!({"image": "data:image/png;base64,AAAAAAAA", "name": "chart"});
    assert_eq!(
        body(output),
        "{\n  \"image\": \"[image/png data: 6 bytes]\",\n  \"name\": \"chart\"\n}"
    );
    let output = json!({"content": [], "structuredContent": {"u": "data:;base64,QUJD"}});
    assert_eq!(
        body(output),
        "{\n  \"u\": \"[text/plain data: 3 bytes]\"\n}"
    );
}

#[test]
fn body_lines_ignore_a_trailing_newline_and_strip_carriage_returns() {
    let text = BodyText::new("a\r\nb\n");
    assert_eq!(text.total_lines(), 2);
    assert_eq!((text.line(1), text.line(2)), ("a", "b"));
    assert_eq!(BodyText::new("").total_lines(), 0);
    let text = BodyText::new("x\n\ny");
    assert_eq!(text.total_lines(), 3);
    assert_eq!(text.line(2), "");
    assert_eq!(text.line_of(0), 1);
    assert_eq!(text.line_of(2), 2);
    assert_eq!(text.line_of(3), 3);
}
