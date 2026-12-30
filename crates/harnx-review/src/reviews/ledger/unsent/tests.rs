// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::reviews::ledger::tests::{agent, parsed, reply, reviewer, thread};
use serde_json::{json, Value};

/// `[author, content_version, edited, [replies, last], reopened, will_reopen]` per reviewer.
fn unsent(changes: Value) -> Value {
    let comment = parsed(thread("c", changes));
    let changes = unsent_changes(&comment);
    let rows = changes.iter().map(|change| {
        json!([
            change.author.reviewer_id(),
            change.content_version,
            change.edited,
            change
                .replies
                .map(|replies| json!([replies.count, replies.last])),
            change.reopened,
            change.will_reopen,
        ])
    });
    rows.collect()
}

fn sent() -> Value {
    json!({"content_version": 2, "first": 1, "last": 1})
}

#[test]
fn a_comment_is_unsent_until_sent_and_again_while_its_text_differs() {
    assert_eq!(
        unsent(json!({})),
        json!([[5, 2, false, null, false, false]])
    );
    assert_eq!(unsent(json!({"sent": sent()})), json!([]));
    let edited = json!({"content_version": 1, "first": 1, "last": 1, "body": "as sent"});
    assert_eq!(
        unsent(json!({"sent": edited})),
        json!([[5, 2, true, null, false, false]])
    );
}

#[test]
fn each_reviewer_has_one_entry_with_their_own_unsent_replies() {
    let replies = json!([
        reply("r1", reviewer(6), None),
        reply("r2", agent(), None),
        reply("r3", reviewer(5), None),
        reply("r4", reviewer(6), None),
        reply("r5", reviewer(7), Some(1)),
        // Sent, so it's neither counted nor the last one.
        reply("r6", reviewer(6), Some(1)),
    ]);
    assert_eq!(
        unsent(json!({"replies": replies})),
        json!([
            [5, 2, false, [1, "r3"], false, false],
            [6, null, false, [2, "r4"], false, false],
        ])
    );
    assert_eq!(
        unsent(json!({"replies": replies, "sent": sent()})),
        json!([
            [6, null, false, [2, "r4"], false, false],
            [5, null, false, [1, "r3"], false, false],
        ])
    );
}

#[test]
fn a_pending_reopening_belongs_to_whoever_reopened() {
    let reopened = json!({
        "sent": sent(), "completed": true, "completed_by": {"human": reviewer(5)},
        "reopened_by": reviewer(6), "replies": [reply("r1", reviewer(5), None)],
    });
    // Reviewer 5's reply leaves the thread completed, because a human completed it.
    assert_eq!(
        unsent(reopened),
        json!([
            [5, null, false, [1, "r1"], false, false],
            [6, null, false, null, true, true],
        ])
    );
}

#[test]
fn sending_a_reply_reopens_what_an_agent_or_someone_unknown_completed() {
    let replied = json!({
        "sent": sent(), "completed": true, "replies": [reply("r1", reviewer(6), None)],
    });
    let mut by_agent = replied.clone();
    by_agent["completed_by"] = json!("agent");
    for changes in [replied, by_agent] {
        assert_eq!(
            unsent(changes),
            json!([[6, null, false, [1, "r1"], false, true]])
        );
    }
}

/// Before the ledger, a draft could be completed without a record of who did it.
#[test]
fn a_draft_completed_before_the_upgrade_opens_when_it_is_sent() {
    assert_eq!(
        unsent(json!({"completed": true})),
        json!([[5, 2, false, null, false, true]])
    );
}
