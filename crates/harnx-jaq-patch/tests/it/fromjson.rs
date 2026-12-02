//! `fromjson` parses message strings with a nesting bound, so a peer can't
//! overflow the stack through a patch that decodes one of its fields.

use crate::common::apply;
use harnx_jaq_patch::{RunFailure, StageFailure};
use serde_json::{json, Value};

fn nested_text(levels: usize) -> String {
    format!("{}{}", "[".repeat(levels), "]".repeat(levels))
}

#[test]
fn deeply_nested_string_fails_instead_of_overflowing_the_stack() {
    // Far deeper than any parser stack survives; unterminated on purpose,
    // as a hostile peer would send it.
    let hostile = "[".repeat(1_000_000);
    let error = apply(&[".state |= fromjson"], json!({ "state": hostile })).unwrap_err();
    assert_eq!(error.failure, StageFailure::Run(RunFailure::Runtime));
    assert_eq!(
        error.to_string(),
        "--test-patch patch 1 of 1 failed during evaluation"
    );
}

#[test]
fn nesting_bound_is_the_default_depth_limit() {
    let at_bound = apply(
        &[".state |= fromjson"],
        json!({ "state": nested_text(127) }),
    )
    .expect("127 levels parse and fit in the depth limit");
    let mut expected = json!([]);
    for _ in 1..127 {
        expected = Value::Array(vec![expected]);
    }
    assert_eq!(at_bound, json!({ "state": expected }));

    // 128 levels still parse; only the stage output check sees the result.
    let parsed = apply(
        &[".state | fromjson | length"],
        json!({ "state": nested_text(128) }),
    );
    assert_eq!(parsed.unwrap(), json!(1));

    let error = apply(
        &[".state | fromjson | length"],
        json!({ "state": nested_text(129) }),
    )
    .unwrap_err();
    assert_eq!(error.failure, StageFailure::Run(RunFailure::Runtime));
}

#[test]
fn brackets_inside_strings_and_comments_do_not_count() {
    let in_strings = format!("[{:?}, \"\\\"{}\"]", "[".repeat(500), "{".repeat(500));
    let output = apply(&[".state |= fromjson"], json!({ "state": in_strings })).unwrap();
    assert_eq!(output["state"][0], json!("[".repeat(500)));

    let commented = format!("# {}\n[1]", "[".repeat(500));
    let output = apply(&[".state |= fromjson"], json!({ "state": commented })).unwrap();
    assert_eq!(output, json!({ "state": [1] }));
}

/// `text` after a comment holding a lone quote.
fn after_commented_quote(text: &str) -> String {
    format!("# \"\n{text}")
}

#[test]
fn a_quote_inside_a_comment_does_not_hide_later_nesting() {
    let sneaky = after_commented_quote(&"[".repeat(10_000));
    let error = apply(&[".state |= fromjson"], json!({ "state": sneaky })).unwrap_err();
    assert_eq!(error.failure, StageFailure::Run(RunFailure::Runtime));

    // At the bound, a commented quote still leaves the count exact.
    let at_bound = after_commented_quote(&nested_text(128));
    let parsed = apply(
        &[".state | fromjson | length"],
        json!({ "state": at_bound }),
    );
    assert_eq!(parsed.unwrap(), json!(1));
    let over = after_commented_quote(&nested_text(129));
    let error = apply(&[".state | fromjson | length"], json!({ "state": over })).unwrap_err();
    assert_eq!(error.failure, StageFailure::Run(RunFailure::Runtime));
}

fn nested_objects(levels: usize) -> String {
    format!("{}1{}", "{\"a\":".repeat(levels), "}".repeat(levels))
}

#[test]
fn object_nesting_counts_toward_the_bound() {
    let parsed = apply(
        &[".state | fromjson | length"],
        json!({ "state": nested_objects(128) }),
    );
    assert_eq!(parsed.unwrap(), json!(1));
    let error = apply(
        &[".state | fromjson | length"],
        json!({ "state": nested_objects(129) }),
    )
    .unwrap_err();
    assert_eq!(error.failure, StageFailure::Run(RunFailure::Runtime));
}

#[test]
fn closing_brackets_end_a_level() {
    // Sibling containers, each 100 deep: depth 101 overall, though the text
    // opens 300 containers in total.
    let arrays = format!("[{}]", vec![nested_text(100); 3].join(","));
    let objects = format!("[{}]", vec![nested_objects(100); 3].join(","));
    for text in [arrays, objects] {
        let parsed = apply(&[".state | fromjson | length"], json!({ "state": text }));
        assert_eq!(parsed.unwrap(), json!(3));
    }
}

/// jaq-json's `parse_many` resumes after an error from wherever the lexer
/// stopped. After the bad escape `\q` that is inside what the depth scan
/// read as a string, so without stopping at the first error the brackets
/// that follow reached the recursive parser. `+ empty` discards the error
/// and asks for the next value.
#[test]
fn parsing_stops_at_the_first_error() {
    let hostile = format!("\"\\q{}", "[".repeat(1_000_000));
    for expression in [
        ".state |= ([fromjson + empty] | length)",
        ".state |= ([{(fromjson): empty}] | length)",
        ".state |= ([try fromjson catch empty] | length)",
    ] {
        let output = apply(&[expression], json!({ "state": hostile.as_str() }));
        assert_eq!(output.unwrap(), json!({ "state": 0 }), "{expression}");
    }
}

#[test]
fn ordinary_fromjson_still_works() {
    let output = apply(
        &[".state |= fromjson"],
        json!({ "state": "{\"a\": [1, 2.5, \"x\", null, true]}" }),
    )
    .unwrap();
    assert_eq!(
        output,
        json!({ "state": { "a": [1, 2.5, "x", null, true] } })
    );
}

#[test]
fn caught_fromjson_errors_do_not_quote_the_input() {
    for text in ["SENTINEL-not-json", &"[".repeat(200)] {
        let output = apply(
            &[".state |= (try fromjson catch .)"],
            json!({ "state": text }),
        )
        .unwrap();
        let caught = output["state"].as_str().expect("error message string");
        assert!(caught.starts_with("fromjson input"), "{caught}");
        assert!(!caught.contains("SENTINEL"), "{caught}");
        assert!(!caught.contains("[["), "{caught}");
    }
}

#[test]
fn caught_type_errors_do_not_carry_the_input() {
    for state in [
        json!({ "secret": "SENTINEL-object" }),
        json!(["SENTINEL-array"]),
        json!(12345),
    ] {
        let output = apply(
            &[".state |= (try fromjson catch .)"],
            json!({ "state": state }),
        )
        .unwrap();
        assert_eq!(output["state"], json!("fromjson input is not a string"));
    }
}
