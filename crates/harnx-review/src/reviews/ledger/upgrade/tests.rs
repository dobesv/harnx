// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::reviews::ledger::tests::{agent, reply, reviewer, thread};
use serde_json::{json, Value};

/// A stored review from before the ledger.
fn stored(comments: Value, reviewers: Value) -> Value {
    json!({
        "target": {"kind": "plan", "plan_url": "cid:plan:a/b/c"},
        "generation": "g", "url": "http://localhost/review",
        "comments": comments, "reviewers": reviewers,
        "created_at": "2026-12-11T00:00:00Z", "updated_at": "2026-12-11T00:00:00Z",
        "submits": 3,
    })
}

/// What `stored` must turn into: `comments` and `submissions` as given, all else unchanged.
fn with_ledger(mut stored: Value, comments: Value, submissions: Value) -> Value {
    stored.as_object_mut().unwrap().remove("reviewers");
    stored["comments"] = comments;
    stored["ledger"] = json!({"submissions": submissions, "deleted": []});
    stored
}

fn upgraded(stored: &Value) -> Value {
    let doc: ReviewDoc = serde_json::from_value(stored.clone()).unwrap();
    serde_json::to_value(upgrade(doc)).unwrap()
}

fn selected(user: u64, ids: &[(&str, u64)]) -> Value {
    let ids = ids
        .iter()
        .map(|(id, version)| json!({"id": id, "content_version": version}));
    json!({"author": reviewer(user), "selected": ids.collect::<Value>()})
}

#[test]
fn a_selection_becomes_a_comment_that_sent_the_comments_and_their_replies() {
    let old_replies = json!([
        reply("r1", agent(), None),
        reply("r2", reviewer(6), None),
        reply("r3", reviewer(5), None),
    ]);
    let old = stored(
        json!([
            thread("selected", json!({"replies": old_replies})),
            thread("draft", json!({"replies": old_replies})),
        ]),
        json!({"5": selected(5, &[("selected", 2)])}),
    );
    let sent_replies = json!([
        reply("r1", agent(), None),
        reply("r2", reviewer(6), Some(3)),
        reply("r3", reviewer(5), Some(3)),
    ]);
    let sent = json!({"content_version": 2, "first": 3, "last": 3});
    let expected = with_ledger(
        old.clone(),
        json!([
            thread("selected", json!({"replies": sent_replies, "sent": sent})),
            thread("draft", json!({"replies": old_replies})),
        ]),
        json!([{"number": 3, "author": reviewer(5), "verdict": "comment", "threads": 1}]),
    );
    assert_eq!(upgraded(&old), expected);
}

#[test]
fn an_empty_selection_becomes_an_approval_of_an_unknown_version() {
    let comments = json!([thread("draft", json!({}))]);
    let old = stored(comments.clone(), json!({"5": selected(5, &[])}));
    let approval =
        json!([{"number": 3, "author": reviewer(5), "verdict": "approve", "threads": 0}]);
    assert_eq!(upgraded(&old), with_ledger(old, comments, approval));
}

/// Adding a comment after a submit removed the reviewer from the record.
#[test]
fn a_withdrawn_reviewer_has_no_verdict() {
    let comments = json!([thread("draft", json!({}))]);
    let old = stored(comments.clone(), json!({}));
    assert_eq!(upgraded(&old), with_ledger(old, comments, json!([])));
}

/// One mismatch hid the whole selection from agents, so none of it counts as sent.
#[test]
fn a_mismatched_selection_sends_nothing_and_leaves_other_reviewers_alone() {
    for mismatch in [("mine", 1), ("deleted", 2), ("someone-elses", 2)] {
        let mine = thread("mine", json!({}));
        let also_mine = thread("also-mine", json!({}));
        let old = stored(
            json!([
                mine,
                also_mine,
                thread("someone-elses", json!({"author": reviewer(6)}))
            ]),
            json!({
                "5": selected(5, &[("also-mine", 2), mismatch]),
                "6": selected(6, &[("someone-elses", 2)]),
            }),
        );
        let sent = json!({"content_version": 2, "first": 3, "last": 3});
        let theirs = thread(
            "someone-elses",
            json!({"author": reviewer(6), "sent": sent}),
        );
        let expected = with_ledger(
            old.clone(),
            json!([mine, also_mine, theirs]),
            json!([{"number": 3, "author": reviewer(6), "verdict": "comment", "threads": 1}]),
        );
        assert_eq!(upgraded(&old), expected, "{mismatch:?}");
    }
}

#[test]
fn a_completed_thread_stays_completed_by_someone_unknown() {
    let old = stored(
        json!([
            thread("sent", json!({"completed": true})),
            thread("draft", json!({"completed": true})),
        ]),
        json!({"5": selected(5, &[("sent", 2)])}),
    );
    let sent = json!({"content_version": 2, "first": 3, "last": 3});
    let expected = with_ledger(
        old.clone(),
        json!([
            thread("sent", json!({"completed": true, "sent": sent})),
            thread("draft", json!({"completed": true})),
        ]),
        json!([{"number": 3, "author": reviewer(5), "verdict": "comment", "threads": 1}]),
    );
    assert_eq!(upgraded(&old), expected);
}

#[test]
fn a_record_without_submits_numbers_everything_zero() {
    let mut old = stored(
        json!([thread(
            "c",
            json!({"replies": [reply("r1", reviewer(6), None)]})
        )]),
        json!({"5": selected(5, &[("c", 2)]), "6": selected(6, &[])}),
    );
    old.as_object_mut().unwrap().remove("submits");
    let sent = json!({"content_version": 2, "first": 0, "last": 0});
    let expected = with_ledger(
        old.clone(),
        json!([thread(
            "c",
            json!({"replies": [reply("r1", reviewer(6), Some(0))], "sent": sent}),
        )]),
        json!([
            {"number": 0, "author": reviewer(5), "verdict": "comment", "threads": 1},
            {"number": 0, "author": reviewer(6), "verdict": "approve", "threads": 0},
        ]),
    );
    assert_eq!(upgraded(&old), expected);
    assert!(upgraded(&old).get("submits").is_none());
}

#[test]
fn upgrading_is_deterministic_and_does_nothing_the_second_time() {
    let old = stored(
        json!([
            thread("a", json!({})),
            thread("b", json!({"author": reviewer(6)}))
        ]),
        json!({
            "7": selected(7, &[]),
            "6": selected(6, &[("b", 2)]),
            "5": selected(5, &[("a", 2)]),
        }),
    );
    let text = |stored: &Value| {
        let doc: ReviewDoc = serde_json::from_value(stored.clone()).unwrap();
        serde_json::to_string(&upgrade(doc)).unwrap()
    };
    let once = text(&old);
    assert_eq!(text(&old), once);
    assert_eq!(text(&serde_json::from_str(&once).unwrap()), once);
    let authors: Vec<_> = upgraded(&old)["ledger"]["submissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|submission| submission["author"]["github_user_id"].clone())
        .collect();
    assert_eq!(authors, [5, 6, 7]);
}
