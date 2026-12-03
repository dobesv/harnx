use super::{render_tool_output, truncate_middle};
use harnx_core::session::ToolOutput;
use serde_json::{json, Value};

fn output(value: Value) -> ToolOutput {
    ToolOutput {
        user_surfaces: Vec::new(),
        id: None,
        name: "media".into(),
        output: value,
        markdown: None,
        content: vec![],
        switch_agent: None,
    }
}

fn assert_media_marker(block: Value, expected: &str) {
    let out = output(json!({"content": [block]}));
    let original = out.output.clone();
    let rendered = render_tool_output(&out, usize::MAX);
    let sanitized: Value = serde_json::from_str(&rendered).unwrap();
    assert_eq!(sanitized["content"][0]["data"], expected);
    assert_eq!(
        out.output, original,
        "compaction must not change stored media"
    );
}

#[test]
fn tier_three_replaces_bare_image_and_audio_data_with_decoded_byte_counts() {
    let cases = [
        (
            json!({"type": "image", "mimeType": "image/png", "data": "AQIDBA=="}),
            "[image/png data: 4 bytes]",
        ),
        (
            json!({"type": "audio", "mime_type": "audio/wav", "data": "AQI="}),
            "[audio/wav data: 2 bytes]",
        ),
        (
            json!({"type": "audio", "mimeType": "audio/ogg", "data": "AQ-_"}),
            "[audio/ogg data: 3 bytes]",
        ),
        (
            json!({"type": "image", "mimeType": "image/png", "data": "AQID\r\nBA=="}),
            "[image/png data: 4 bytes]",
        ),
        (
            json!({"type": "image", "data": "AQID"}),
            "[image data: 3 bytes]",
        ),
        (
            json!({"type": "audio", "data": ""}),
            "[audio data: 0 bytes]",
        ),
    ];
    for (block, expected) in cases {
        assert_media_marker(block, expected);
    }
}

#[test]
fn tier_three_preserves_redacted_media_references_and_non_media_data() {
    let value = json!({"content": [
        {"type": "image", "mime_type": "image/png", "data": "<image: image/png, 8 base64 chars>"},
        {"type": "audio", "mimeType": "audio/wav", "data": "[audio/wav data: 2 bytes]"},
        {"type": "image", "data": "cid:media:test/image"},
        {"type": "image", "data": "https://example.com/image.png"},
        {"type": "audio", "data": null},
        {"type": "image"},
        {"type": "text", "data": "AQIDBA=="}
    ]});
    let rendered = render_tool_output(&output(value.clone()), usize::MAX);
    assert_eq!(serde_json::from_str::<Value>(&rendered).unwrap(), value);
}

#[test]
fn tier_three_sanitizes_nested_media_and_inline_urls() {
    let out = output(json!({"nested": {"content": [
        {"type": "image", "mimeType": "image/png", "data": "AQIDBA=="},
        {"type": "audio", "mimeType": "audio/wav", "data": "data:audio/wav;base64,AQI="}
    ]}}));
    let rendered = render_tool_output(&out, usize::MAX);
    assert!(!rendered.contains("AQIDBA==") && !rendered.contains("AQI="));
    assert!(rendered.contains("[image/png data: 4 bytes]"));
    assert!(rendered.contains("[audio/wav data: 2 bytes]"));
}

#[test]
fn tier_three_removes_bare_payload_before_truncating() {
    let out = output(json!({"content": [
        {"type": "audio", "mimeType": "audio/wav", "data": "AQID".repeat(2000)}
    ], "note": "padding ".repeat(60)}));
    let raw = serde_json::to_string(&out.output).unwrap();
    assert!(truncate_middle(&raw, 240).contains("AQID"));
    let rendered = render_tool_output(&out, 240);
    assert!(!rendered.contains("AQID"));
    assert!(rendered.chars().count() <= 240 && rendered.contains("[audio/wav data: 6000 bytes]"));
}

#[test]
fn bare_media_blocks_do_not_change_tool_summary_precedence() {
    let mut value = json!({
        "_meta": {"harnx.dev/compaction": "explicit data:image/png;base64,AQID"},
        "content": [
            {"type": "image", "mimeType": "image/png", "data": "AQIDBA=="},
            {"type": "text", "text": "user summary"}
        ]
    });
    assert_eq!(
        render_tool_output(&output(value.clone()), 100),
        "explicit [image/png data: 3 bytes]"
    );
    value.as_object_mut().unwrap().remove("_meta");
    assert_eq!(render_tool_output(&output(value), 100), "user summary");
}

/// The URL scanner never sees serialized JSON: a `data:` in one string
/// can't run across the quotes to a comma in the next, and quoted or
/// escaped parameters inside one string still hide nothing.
#[test]
fn json_quoting_never_reaches_the_url_scanner() {
    let crossing = json!(["data:foo", "x,QUJD"]);
    let rendered = render_tool_output(&output(crossing.clone()), usize::MAX);
    assert_eq!(rendered, crossing.to_string());
    let text = super::media::sanitize_text(&crossing.to_string()).into_owned();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), crossing);

    let links = json!({"links": [
        "data:image/png;name=O'Brien.png;base64,SENTINEL",
        "data:text/plain;charset=\"utf-8\",SENTINEL",
        "data:image/png;name=C:\\dir\\a.png;base64,SENTINEL",
    ]});
    let text = super::media::sanitize_text(&links.to_string()).into_owned();
    assert!(!text.contains("SENTINEL"), "{text}");
    let parsed: Value = serde_json::from_str(&text).expect("still JSON");
    assert_eq!(parsed["links"][1], "[text/plain data: 8 bytes]");
}

/// A media block's `mimeType` is untrusted: one that isn't a plain MIME
/// token (here, a whole `data:` URI) never reaches the marker, which falls
/// back to the block's type.
#[test]
fn media_marker_never_copies_an_untrusted_mime_type() {
    let long = "a".repeat(harnx_core::trace_capture::MAX_MIME_LEN + 1);
    let cases = [
        (
            json!({"type": "image", "data": "QUJDRA==", "mimeType": "data:text/plain,U0VOU0lUSVZF"}),
            "[image data: 4 bytes]",
        ),
        (
            json!({"type": "audio", "data": "QUJD", "mime_type": "audio/wav;x=\"y\""}),
            "[audio data: 3 bytes]",
        ),
        (
            json!({"type": "image", "data": "QUJD", "mimeType": long}),
            "[image data: 3 bytes]",
        ),
        (
            json!({"type": "image", "data": "QUJD", "mimeType": ""}),
            "[image data: 3 bytes]",
        ),
    ];
    for (block, expected) in cases {
        assert_media_marker(block, expected);
    }
    let out = output(json!({"content": [
        {"type": "image", "data": "QUJDRA==", "mimeType": "data:text/plain,U0VOU0lUSVZF"}
    ]}));
    let rendered = render_tool_output(&out, usize::MAX);
    assert!(!rendered.contains("U0VOU0lUSVZF"), "{rendered}");
    let text = super::media::sanitize_text(&out.output.to_string()).into_owned();
    assert!(!text.contains("U0VOU0lUSVZF"), "{text}");
}

/// A `data:` URL in an object key is replaced like one in a value, in a
/// tool output and in JSON held in a string.
#[test]
fn data_urls_in_object_keys_are_replaced() {
    let value = json!({
        "data:image/png;base64,S0VZU0VOVElORUw=": 1,
        "nested": {"see data:text/plain,S0VZU0VOVElORUw": [true]},
    });
    let rendered = render_tool_output(&output(value.clone()), usize::MAX);
    assert!(!rendered.contains("S0VZU0VOVElORUw"), "{rendered}");
    let parsed: Value = serde_json::from_str(&rendered).unwrap();
    assert_eq!(parsed["[image/png data: 11 bytes]"], 1, "{rendered}");
    assert_eq!(
        parsed["nested"]["see [text/plain data: 15 bytes]"],
        json!([true])
    );

    let text = super::media::sanitize_text(&value.to_string()).into_owned();
    assert!(!text.contains("S0VZU0VOVElORUw"), "{text}");
    let held = json!({"args": value.to_string()});
    let rendered = render_tool_output(&output(held), usize::MAX);
    assert!(!rendered.contains("S0VZU0VOVElORUw"), "{rendered}");
}

/// Text that `strip_data_urls` would cut but structured sanitizing keeps:
/// a `data:` with no comma in one JSON string, then a comma in the next.
const CROSSING: &str = r#"["data:foo","x,QUJD"]"#;

/// Tiers 1 and 2 and JSON nested in a string go through `sanitize_text`,
/// which parses JSON; a plain text scan would read across the quotes.
#[test]
fn summarizer_tiers_sanitize_text_as_json() {
    assert_ne!(super::media::strip_data_urls(CROSSING), CROSSING);
    let tier_one = json!({"_meta": {"harnx.dev/compaction": CROSSING}});
    assert_eq!(render_tool_output(&output(tier_one), usize::MAX), CROSSING);
    let tier_two = json!({"content": [{"type": "text", "text": CROSSING}]});
    assert_eq!(render_tool_output(&output(tier_two), usize::MAX), CROSSING);
    let nested = json!({"args": CROSSING});
    let rendered = render_tool_output(&output(nested.clone()), usize::MAX);
    assert_eq!(serde_json::from_str::<Value>(&rendered).unwrap(), nested);
    // Plain text in those tiers still loses its payloads.
    let tier_one = json!({"_meta": {"harnx.dev/compaction": "see data:image/png;base64,QUJD"}});
    assert_eq!(
        render_tool_output(&output(tier_one), usize::MAX),
        "see [image/png data: 3 bytes]"
    );
}

/// The trace rendering's tiers 1 and 2 hold text the shared redactor
/// already redacted, and leave it alone: the summarizer's sanitizing would
/// turn `data:<mime>;base64,[omitted N bytes]` into a second marker.
#[test]
fn redacted_tiers_are_not_sanitized_again() {
    let redacted = "see data:image/png;base64,[omitted 4 bytes]";
    assert_ne!(super::media::sanitize_text(redacted), redacted);
    let tier_one = json!({"_meta": {"harnx.dev/compaction": redacted}});
    assert_eq!(
        super::render_redacted_tool_output(&output(tier_one), usize::MAX),
        redacted
    );
    let tier_two = json!({"content": [{"type": "text", "text": redacted}]});
    assert_eq!(
        super::render_redacted_tool_output(&output(tier_two), usize::MAX),
        redacted
    );
    let tier_three = json!(["data:foo", 123]);
    assert_eq!(
        super::render_redacted_tool_output(&output(tier_three), usize::MAX),
        r#"["data:foo",123]"#
    );
}

/// JSON in a string that repeats a key reaches the summarizer as serde's
/// parse (the last value of each key), sanitized: a `data:` URL in the
/// dropped earlier value is gone with it, and one in the surviving value
/// becomes a marker like anywhere else.
#[test]
fn duplicate_key_json_strings_are_sanitized_from_their_parse() {
    let dropped = r#"{"a":"data:text/plain,U0VOU0lUSVZF","a":"kept","note":"other text"}"#;
    let sanitized = super::media::sanitize_text(dropped).into_owned();
    assert!(!sanitized.contains("U0VOU0lUSVZF"), "{sanitized}");
    let parsed: Value = serde_json::from_str(&sanitized).unwrap();
    assert_eq!(parsed["a"], "kept", "{sanitized}");
    assert_eq!(parsed["note"], "other text", "{sanitized}");

    let surviving = concat!(
        r#"{"a":1,"a":"data:image/png;base64,U0VOU0lUSVZF","#,
        r#""img":{"type":"image","data":"QUJDRA==","mimeType":"image/png"},"#,
        r#""img":{"type":"audio","data":"U0VOU0lUSVZF","mimeType":"audio/wav"}}"#,
    );
    let sanitized = super::media::sanitize_text(surviving).into_owned();
    assert!(!sanitized.contains("U0VOU0lUSVZF"), "{sanitized}");
    let parsed: Value = serde_json::from_str(&sanitized).unwrap();
    assert_eq!(parsed["a"], "[image/png data: 9 bytes]", "{sanitized}");
    assert_eq!(parsed["img"]["type"], "audio", "{sanitized}");
    assert_eq!(parsed["img"]["data"], "[audio/wav data: 9 bytes]");

    // The same strings held in a tool output, as string-form arguments are.
    for text in [dropped, surviving] {
        let out = output(json!({"args": text, "other": "unchanged"}));
        let rendered = render_tool_output(&out, usize::MAX);
        assert!(!rendered.contains("U0VOU0lUSVZF"), "{rendered}");
        let parsed: Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["other"], "unchanged");
        let args: Value = serde_json::from_str(parsed["args"].as_str().unwrap()).unwrap();
        assert!(args.is_object(), "{rendered}");
    }
}

/// Arguments holding a JSON string with an MCP image block: the outer
/// serialization escapes its quotes, so no textual check of the serialized
/// arguments would see the block.
#[test]
fn media_in_json_held_in_a_string_is_replaced() {
    let block = json!({"type": "image", "data": "QUJDRA==", "mimeType": "image/png"}).to_string();
    for arguments in [json!(block), json!({"payload": block})] {
        let sanitized = super::media::sanitized_json(&arguments);
        assert!(!sanitized.contains("QUJDRA=="), "{sanitized}");
        assert!(
            sanitized.contains("[image/png data: 4 bytes]"),
            "{sanitized}"
        );
    }
    // Nothing to replace: the value is serialized as is.
    let plain = json!({"path": "a.txt", "note": "{\"type\": \"text\"}"});
    assert_eq!(
        super::media::sanitized_json(&plain),
        serde_json::to_string(&plain).unwrap()
    );
}
