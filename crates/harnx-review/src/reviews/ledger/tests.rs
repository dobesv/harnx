// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    range::{sent_in_range, SentOriginal, SubmissionRange},
    *,
};
use crate::reviews::model::test_support;
use serde_json::{json, Value};

pub(crate) fn reviewer(id: u64) -> Value {
    json!({"kind": "github", "github_user_id": id, "login": format!("user{id}")})
}

pub(crate) fn agent() -> Value {
    json!({"kind": "machine", "principal": "agent"})
}

pub(crate) fn reply(id: &str, author: Value, sent: Option<u64>) -> Value {
    let mut reply = json!({
        "id": id, "author": author, "body": format!("body of {id}"),
        "created_at": "2026-12-11T01:00:00Z",
    });
    if let Some(sent) = sent {
        reply["sent"] = json!(sent);
    }
    reply
}

/// An unsent comment by reviewer 5 at content version 2, with `changes` applied to its fields.
pub(crate) fn thread(id: &str, changes: Value) -> Value {
    let mut thread = json!({
        "id": id, "author": reviewer(5), "content_version": 2, "version": 5,
        "body": format!("body of {id}"),
        "anchor": {"plan": {"item_url": "cid:plan:a/b/c", "revision": 3}, "url": "http://h/#c"},
        "replies": [], "completed": false,
        "created_at": "2026-12-11T00:00:00Z", "updated_at": "2026-12-11T02:00:00Z",
    });
    for (field, value) in changes.as_object().unwrap() {
        thread[field] = value.clone();
    }
    thread
}

pub(crate) fn parsed(thread: Value) -> ReviewComment {
    serde_json::from_value(thread).unwrap()
}

fn sent_in(first: u64, last: u64) -> Value {
    json!({"content_version": 2, "first": first, "last": last})
}

pub(crate) fn submission(number: u64, user: u64, verdict: &str) -> Value {
    json!({"number": number, "author": reviewer(user), "verdict": verdict, "threads": 1})
}

pub(crate) fn ledger(submissions: Value, deleted: Value) -> ReviewLedger {
    serde_json::from_value(json!({"submissions": submissions, "deleted": deleted})).unwrap()
}

pub(crate) fn review(threads: Vec<Value>, ledger: ReviewLedger) -> ReviewDoc {
    let mut doc = test_support::doc();
    doc.comments = threads.into_iter().map(parsed).collect();
    doc.reviewers = None;
    doc.ledger = Some(ledger);
    doc
}

/// The submission numbers, `(thread, original)` pairs and deletion count after `since`.
type Range<'a> = (Vec<u64>, Vec<(&'a str, Option<SentOriginal>)>, usize);
fn range(doc: &ReviewDoc, since: Option<u64>) -> Range<'_> {
    let range = SubmissionRange {
        after: since,
        through: u64::MAX,
    };
    let range = sent_in_range(doc, range).unwrap();
    let threads = range.threads.iter();
    (
        range.submissions.iter().map(|s| s.number).collect(),
        threads.map(|thread| (thread.id, thread.original)).collect(),
        range.deleted,
    )
}

#[test]
fn ledger_records_keep_their_stored_form() {
    let stored = json!({
        "submissions": [
            {"number": 4, "author": reviewer(5), "verdict": "request_changes", "message": "fix it",
             "threads": 2, "submitted_at": "2026-12-11T00:00:00Z", "plan_version": "v1-nats-ab",
             "key": "k", "request": "r"},
            {"number": 5, "author": reviewer(6), "verdict": "approve", "threads": 0},
        ],
        "deleted": [{"id": "gone", "last_sent": 3}],
    });
    let history: ReviewLedger = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(serde_json::to_value(&history).unwrap(), stored);

    for completed_by in [json!({"human": reviewer(6)}), json!("agent")] {
        let stored = thread(
            "c",
            json!({
                "sent": {"content_version": 1, "first": 1, "last": 2, "body": "sent text"},
                "reopened_by": reviewer(5), "reopened_in": 3, "completed_by": completed_by,
                "agent_version": 4, "completed": true, "unsubmitted_by": ["user6"],
                "replies": [reply("r1", reviewer(6), Some(2)), reply("r2", agent(), None)],
            }),
        );
        let comment = parsed(stored.clone());
        assert_eq!(serde_json::to_value(&comment).unwrap(), stored);
    }
}

#[test]
fn a_comment_after_an_approval_leaves_the_approval_standing() {
    let ledger = ledger(
        json!([
            submission(1, 7, "comment"),
            submission(2, 5, "approve"),
            submission(3, 6, "approve"),
            submission(4, 5, "comment"),
            submission(5, 6, "comment"),
            submission(6, 6, "request_changes"),
            submission(7, 7, "comment"),
        ]),
        json!([]),
    );
    let standing: Vec<_> = standing_verdicts(&ledger)
        .into_iter()
        .map(|s| (s.author.reviewer_id().unwrap(), s.verdict, s.number))
        .collect();
    assert_eq!(
        standing,
        [
            (5, ReviewVerdict::Approve, 2),
            (6, ReviewVerdict::RequestChanges, 6),
            (7, ReviewVerdict::Comment, 7),
        ]
    );
}

/// Otherwise a question asked after requesting changes would withdraw the request.
#[test]
fn a_comment_after_requested_changes_leaves_them_standing() {
    let submissions = json!([
        submission(1, 5, "request_changes"),
        submission(2, 5, "comment")
    ]);
    let ledger = ledger(submissions, json!([]));
    let standing = standing_verdicts(&ledger);
    assert_eq!(standing.len(), 1);
    let kept = standing[0];
    assert_eq!(
        (kept.verdict, kept.number),
        (ReviewVerdict::RequestChanges, 1)
    );
}

#[test]
fn a_renamed_reviewer_has_one_standing_verdict() {
    let mut renamed = submission(2, 5, "request_changes");
    renamed["author"]["login"] = json!("renamed");
    let ledger = ledger(json!([submission(1, 5, "approve"), renamed]), json!([]));
    let standing = standing_verdicts(&ledger);
    assert_eq!(standing.len(), 1);
    assert_eq!(standing[0].verdict, ReviewVerdict::RequestChanges);
}

#[test]
fn a_thread_sent_twice_is_listed_once_in_a_range() {
    let doc = review(
        vec![
            thread("twice", json!({"sent": sent_in(1, 3)})),
            thread("draft", json!({})),
        ],
        ledger(
            json!([submission(1, 5, "comment"), submission(3, 5, "comment")]),
            json!([]),
        ),
    );
    let new = ("twice", Some(SentOriginal::New));
    let edited = ("twice", Some(SentOriginal::Edited));
    assert_eq!(range(&doc, None), (vec![1, 3], vec![new], 0));
    assert_eq!(range(&doc, Some(0)), (vec![1, 3], vec![new], 0));
    assert_eq!(range(&doc, Some(1)), (vec![3], vec![edited], 0));
    assert_eq!(range(&doc, Some(3)), (vec![], vec![], 0));
}

#[test]
fn a_reply_sent_before_the_original_comment_brings_the_thread_into_the_range() {
    let sent_reply = json!([
        reply("r1", reviewer(6), Some(1)),
        reply("r2", agent(), None)
    ]);
    let submissions = json!([submission(1, 6, "comment"), submission(2, 5, "comment")]);
    let before = review(
        vec![thread("c", json!({"replies": sent_reply}))],
        ledger(json!([submissions[0]]), json!([])),
    );
    assert_eq!(range(&before, Some(0)), (vec![1], vec![("c", None)], 0));
    let after = review(
        vec![thread(
            "c",
            json!({"replies": sent_reply, "sent": sent_in(2, 2)}),
        )],
        ledger(submissions, json!([])),
    );
    let new = ("c", Some(SentOriginal::New));
    assert_eq!(range(&after, Some(0)), (vec![1, 2], vec![new], 0));
    assert_eq!(range(&after, Some(1)), (vec![2], vec![new], 0));
    assert_eq!(range(&after, Some(2)), (vec![], vec![], 0));
}

#[test]
fn a_later_reply_or_reopening_does_not_make_the_original_look_changed() {
    let doc = review(
        vec![
            thread(
                "replied",
                json!({"sent": sent_in(1, 1), "replies": [reply("r1", reviewer(5), Some(2))]}),
            ),
            thread("reopened", json!({"sent": sent_in(1, 1), "reopened_in": 2})),
            thread("unchanged", json!({"sent": sent_in(1, 1)})),
        ],
        ledger(json!([submission(2, 5, "comment")]), json!([])),
    );
    let threads = vec![("replied", None), ("reopened", None)];
    assert_eq!(range(&doc, Some(1)), (vec![2], threads, 0));
}

#[test]
fn only_deletions_of_threads_sent_in_the_range_are_counted() {
    let deleted = json!([{"id": "before", "last_sent": 1}, {"id": "inside", "last_sent": 3}]);
    let doc = review(vec![], ledger(json!([]), deleted));
    assert_eq!(range(&doc, None).2, 2);
    assert_eq!(range(&doc, Some(1)).2, 1);
    assert_eq!(range(&doc, Some(3)).2, 0);
}

#[test]
fn a_thread_reopened_by_a_later_submit_and_then_deleted_counts_from_the_reopening() {
    let reopened = thread("c", json!({"sent": sent_in(1, 1), "reopened_in": 2}));
    let deleted = deleted_thread(&parsed(reopened)).unwrap();
    assert_eq!(
        serde_json::to_value(&deleted).unwrap(),
        json!({"id": "c", "last_sent": 2})
    );
    let doc = review(vec![], ledger(json!([]), json!([deleted])));
    assert_eq!(range(&doc, Some(1)).2, 1);
    assert_eq!(range(&doc, Some(2)).2, 0);
}

#[test]
fn deleting_a_thread_keeps_a_record_only_if_a_human_message_was_sent() {
    let draft = json!({"replies": [reply("r1", reviewer(5), None), reply("r2", agent(), None)]});
    assert_eq!(deleted_thread(&parsed(thread("c", draft))), None);
    let replied = json!({"sent": sent_in(1, 2), "replies": [reply("r1", reviewer(5), Some(4))]});
    let kept = deleted_thread(&parsed(thread("c", replied))).unwrap();
    assert_eq!(kept.last_sent, 4);
}

/// Records upgraded from before submits were counted have submissions with the number 0.
#[test]
fn a_range_from_submission_zero_differs_from_everything() {
    let doc = review(
        vec![thread("c", json!({"sent": sent_in(0, 0)}))],
        ledger(json!([submission(0, 5, "comment")]), json!([])),
    );
    let new = ("c", Some(SentOriginal::New));
    assert_eq!(range(&doc, None), (vec![0], vec![new], 0));
    assert_eq!(range(&doc, Some(0)), (vec![], vec![], 0));
}

#[test]
fn a_review_without_a_ledger_has_no_range() {
    let any = SubmissionRange::only(1);
    assert_eq!(sent_in_range(&test_support::doc(), any), None);
}

/// A repeated notification is about its own submission, whatever was submitted since.
#[test]
fn a_range_of_one_submission_leaves_out_what_came_before_and_after() {
    let doc = review(
        vec![
            thread("before", json!({"sent": sent_in(1, 1)})),
            thread("new", json!({"sent": sent_in(2, 3)})),
            thread("edited", json!({"sent": sent_in(1, 2)})),
            thread(
                "replied",
                json!({"sent": sent_in(1, 3), "replies": [reply("r", reviewer(6), Some(2))]}),
            ),
            thread("reopened", json!({"sent": sent_in(1, 1), "reopened_in": 2})),
            thread("after", json!({"sent": sent_in(3, 3)})),
        ],
        ledger(
            json!([
                submission(1, 5, "comment"),
                submission(2, 5, "comment"),
                submission(3, 5, "approve"),
            ]),
            json!([{"id": "x", "last_sent": 1}, {"id": "y", "last_sent": 2}, {"id": "z", "last_sent": 3}]),
        ),
    );
    let sent = sent_in_range(&doc, SubmissionRange::only(2)).unwrap();
    let threads: Vec<_> = sent.threads.iter().map(|t| (t.id, t.original)).collect();
    assert_eq!(
        threads,
        [
            ("new", Some(SentOriginal::New)),
            ("edited", Some(SentOriginal::Edited)),
            ("replied", None),
            ("reopened", None),
        ]
    );
    let numbers: Vec<_> = sent.submissions.iter().map(|s| s.number).collect();
    assert_eq!((numbers, sent.deleted), (vec![2], 1));
}

/// Upgraded records can have a submission 0.
#[test]
fn a_range_of_only_submission_zero_has_just_that_one() {
    let range = SubmissionRange::only(0);
    assert!(range.contains(0) && !range.contains(1));
    assert!(!SubmissionRange::only(1).contains(0));
}
