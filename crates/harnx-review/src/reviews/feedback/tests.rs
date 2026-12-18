// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn stored() -> ReviewVersion {
    serde_json::from_value(json!({
        "revision": 9,
        "review": {
            "target": {"kind": "plan", "plan_url": "cid:plan:a/b/c"},
            "generation": "g", "url": "http://localhost/plans/p",
            "comments": [], "reviewers": {},
            "created_at": "2026-12-11T00:00:00Z", "updated_at": "2026-12-11T00:00:00Z"
        }
    }))
    .unwrap()
}

#[test]
fn pages_bound_escaped_unicode_text_and_variable_metadata_and_recover_every_byte() {
    let review = stored();
    // The entire payload, not just bodies, must be pageable. Include data that expands when
    // escaped, multi-byte characters, and a selection far bigger than a page.
    let text = serde_json::to_string(&json!({
        "body": "\u{0000}\\\"é🦀".repeat(20_000),
        "reviewers": (0..10_000).map(|n| json!({"id": n, "selected": ["c"]})).collect::<Vec<_>>()
    }))
    .unwrap();
    let mut query = FeedbackQuery::default();
    let mut recovered = String::new();
    loop {
        let page = feedback_page(&review.review.target, Some("g"), Some(9), &query, &text).unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES);
        recovered.push_str(page["text"].as_str().unwrap());
        match page["next_byte_offset"].as_u64() {
            Some(next) => {
                assert_eq!(next as usize, recovered.len());
                query.byte_offset = Some(next as usize);
            }
            None => break,
        }
    }
    assert_eq!(recovered, text);
    for offset in [usize::MAX, 1] {
        query.byte_offset = Some(offset);
        assert!(feedback_page(&review.review.target, Some("g"), Some(9), &query, "é").is_err());
    }
}

#[test]
fn continuation_requires_pins_and_rejects_changed_or_expired_feedback() {
    let review = stored();
    let target = &review.review.target;
    let mut query = FeedbackQuery {
        byte_offset: Some(1),
        ..Default::default()
    };
    assert_eq!(
        read_feedback(target, Some(&review), Value::Null, &query)
            .unwrap_err()
            .code,
        "invalid_request"
    );
    query.generation = Some("g".into());
    query.revision = Some(8);
    assert_eq!(
        read_feedback(target, Some(&review), Value::Null, &query)
            .unwrap_err()
            .code,
        "feedback_changed"
    );
    query.revision = Some(9);
    query.generation = Some("old".into());
    assert_eq!(
        read_feedback(target, Some(&review), Value::Null, &query)
            .unwrap_err()
            .code,
        "feedback_changed"
    );
    query.generation = Some("g".into());
    assert_eq!(
        read_feedback(target, None, Value::Null, &query)
            .unwrap_err()
            .code,
        "feedback_changed"
    );
    query.byte_offset = Some(0);
    let first = read_feedback(target, Some(&review), Value::Null, &query).unwrap();
    assert_eq!(first["ready"], false);
    assert_eq!(first["generation"], "g");
    assert_eq!(first["revision"], 9);
}

#[test]
fn metadata_itself_cannot_overflow_a_page() {
    let target = ReviewTarget::Plan {
        plan_url: "p".repeat(PAGE_BYTES),
    };
    assert!(feedback_page(
        &target,
        Some("g"),
        Some(1),
        &FeedbackQuery::default(),
        "body"
    )
    .is_err());
}
