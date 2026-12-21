// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use serde_json::json;

fn message(error: ToolInvokeError) -> String {
    match error {
        ToolInvokeError::Recoverable(message) => message,
        other => panic!("expected a recoverable error, got {other:?}"),
    }
}

#[test]
fn budget_defaults_and_bounds() {
    assert_eq!(budget(None).unwrap(), DEFAULT_OUTPUT_BYTES);
    assert_eq!(budget(Some(4096)).unwrap(), 4096);
    assert_eq!(budget(Some(524_288)).unwrap(), 524_288);
    for bad in [0, 4095, 524_289, u64::MAX] {
        let message = message(budget(Some(bad)).unwrap_err());
        assert!(message.starts_with("invalid_request:"), "{message}");
    }
}

#[test]
fn escaped_len_matches_serde_json() {
    let text = "a\"b\\c\nd\te\u{1}f\u{7f}é漢🎉/\r\u{8}\u{c}";
    let encoded = serde_json::to_string(text).unwrap();
    assert_eq!(escaped_len(text), encoded.len() - 2);
}

#[test]
fn cut_keeps_head_and_tail_within_room() {
    let text = format!("{}{}", "é\"".repeat(5000), "TAIL");
    for room in [10, 100, 1000, 4000] {
        let (out, was_cut) = cut(&text, room, Cut::HeadTail);
        assert!(was_cut);
        assert!(
            escaped_len(&out) <= room,
            "room {room}: {}",
            escaped_len(&out)
        );
    }
    let (out, _) = cut(&text, 1000, Cut::HeadTail);
    assert!(out.starts_with("é\""), "{out}");
    assert!(out.ends_with("TAIL"), "{out}");
    assert!(out.contains("bytes omitted"), "{out}");
    let (out, was_cut) = cut("short", 100, Cut::HeadTail);
    assert_eq!((out.as_str(), was_cut), ("short", false));
    let (out, _) = cut(&text, 1000, Cut::Prefix);
    assert!(!out.contains("omitted") && escaped_len(&out) <= 1000);
}

#[test]
fn fit_text_cuts_to_the_budget() {
    let body = "漢字\"\n".repeat(20_000);
    let mut result = json!({"title": "t", "body": body, "complete": true});
    let field = TextField {
        key: "body",
        flag: "body_truncated",
        how: Cut::HeadTail,
    };
    fit_text(&mut result, field, 4096).unwrap();
    assert!(encoded_len(&result) <= 4096, "{}", encoded_len(&result));
    assert!(encoded_len(&result) > 3500, "budget left unused");
    assert_eq!(result["body_truncated"], true);
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "output_budget");

    let mut small = json!({"body": "fits", "complete": true});
    fit_text(&mut small, field, 4096).unwrap();
    assert_eq!(small, json!({"body": "fits", "complete": true}));

    let mut huge = json!({"title": "x".repeat(5000), "body": "b", "complete": true});
    let message = message(fit_text(&mut huge, field, 4096).unwrap_err());
    assert!(message.starts_with("output_budget_too_small:"), "{message}");
}

fn files_field() -> ListField<'static> {
    ListField {
        path: &["files"],
        omitted: "omitted_items",
        text: None,
        already_omitted: 0,
    }
}

#[test]
fn fit_list_drops_trailing_items() {
    let items: Vec<Value> = (0..1000)
        .map(|i| json!({"filename": format!("src/é{i}.rs"), "additions": i}))
        .collect();
    let mut result = json!({"pull_request": "o/r#7", "complete": true});
    let included = fit_list(&mut result, files_field(), items, 4096).unwrap();
    assert!(encoded_len(&result) <= 4096);
    assert!(included > 50 && included < 1000, "{included}");
    assert_eq!(result["files"].as_array().unwrap().len(), included);
    assert_eq!(result["omitted_items"], 1000 - included);
    assert_eq!(result["complete"], false);
    assert_eq!(result["files"][0]["filename"], "src/é0.rs");

    let mut whole = json!({"complete": true});
    fit_list(&mut whole, files_field(), vec![json!({"a": 1})], 4096).unwrap();
    assert_eq!(
        whole,
        json!({"complete": true, "files": [{"a": 1}], "omitted_items": 0})
    );
}

#[test]
fn fit_list_keeps_upstream_reason_and_cuts_text() {
    let items = vec![
        json!({"id": 1, "body": "short"}),
        json!({"id": 2, "body": "\u{1}x".repeat(10_000)}),
        json!({"id": 3, "body": "never"}),
    ];
    let mut result = json!({"complete": false, "incomplete_reason": "page_cap"});
    let field = ListField {
        path: &["items"],
        omitted: "omitted_items",
        text: Some("body"),
        already_omitted: 4,
    };
    let included = fit_list(&mut result, field, items, 4096).unwrap();
    assert_eq!(included, 2);
    assert!(encoded_len(&result) <= 4096);
    assert_eq!(result["items"][1]["body_truncated"], true);
    assert_eq!(result["omitted_items"], 5);
    assert_eq!(result["incomplete_reason"], "page_cap");
}

#[test]
fn fit_list_nested_path_and_too_small() {
    let mut result = json!({"combined_status": {"state": "success"}, "complete": true});
    let field = ListField {
        path: &["combined_status", "statuses"],
        omitted: "omitted_statuses",
        text: None,
        already_omitted: 0,
    };
    fit_list(&mut result, field, vec![json!({"context": "ci"})], 4096).unwrap();
    assert_eq!(result["combined_status"]["statuses"][0]["context"], "ci");

    let mut huge = json!({"title": "x".repeat(5000), "complete": true});
    let message = message(fit_list(&mut huge, files_field(), vec![], 4096).unwrap_err());
    assert!(message.starts_with("output_budget_too_small:"), "{message}");
}
