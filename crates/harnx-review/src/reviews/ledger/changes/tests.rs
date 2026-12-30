// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::reviews::{
    agent_view::{sent_text, version_for_agents},
    ledger::{
        tests::{agent, parsed, reply, reviewer, thread},
        unsent::unsent_changes,
    },
};
use serde_json::{json, Value};

fn human(id: u64) -> CompletedBy {
    CompletedBy::Human(serde_json::from_value(reviewer(id)).unwrap())
}

/// A thread by reviewer 5, sent in submission 1, with `changes` applied to its fields.
fn sent(changes: Value) -> ReviewComment {
    let mut fields = json!({"sent": {"content_version": 2, "first": 1, "last": 1}});
    for (field, value) in changes.as_object().unwrap() {
        fields[field] = value.clone();
    }
    parsed(thread("c", fields))
}

fn completed_by(by: Value) -> ReviewComment {
    sent(json!({"completed": true, "completed_by": by}))
}

/// `[completed, who completed it, who has a pending reopening]`.
fn state(comment: &ReviewComment) -> Value {
    let by = comment.completed_by.as_ref().map(|by| match by {
        CompletedBy::Human(author) => json!(author.reviewer_id()),
        CompletedBy::Agent => json!("agent"),
    });
    let reopened_by = comment.reopened_by.as_ref();
    let reopened_by = reopened_by.map(|author| author.reviewer_id());
    json!([comment.completed, by, reopened_by])
}

/// What agents and browsers check their next request against. Every thread here starts at 5.
fn versions(comment: &ReviewComment) -> (u64, u64) {
    (version_for_agents(comment), comment.version)
}

/// Whether each reviewer's unsent changes will open the thread when they submit.
fn will_reopen(comment: &ReviewComment) -> Vec<(u64, bool)> {
    let changes = unsent_changes(comment);
    let rows = changes.iter();
    rows.map(|change| (change.author.reviewer_id().unwrap(), change.will_reopen))
        .collect()
}

#[test]
fn a_human_reopening_a_sent_thread_stays_pending() {
    for by in [json!({"human": reviewer(5)}), json!("agent"), json!(null)] {
        let mut comment = completed_by(by.clone());
        let before = state(&comment);
        assert!(set_completed(&mut comment, &human(6), false), "{by}");
        assert_eq!(state(&comment), json!([true, before[1], 6]));
        assert_eq!(versions(&comment), (5, 6));
        assert_eq!(will_reopen(&comment), [(6, true)]);
        // Reviewers see it open now, so a second one has nothing to reopen.
        assert!(!set_completed(&mut comment, &human(5), false));
        assert_eq!(state(&comment), json!([true, before[1], 6]));
        assert_eq!(versions(&comment), (5, 6));
    }
}

#[test]
fn a_human_reopening_a_thread_that_was_never_sent_opens_it_at_once() {
    let draft = json!({"completed": true, "completed_by": {"human": reviewer(5)}});
    let mut comment = parsed(thread("c", draft));
    assert!(set_completed(&mut comment, &human(5), false));
    assert_eq!(state(&comment), json!([false, null, null]));
    assert_eq!(versions(&comment), (6, 6));
}

/// The original is a draft, but agents see the thread because of the sent reply.
#[test]
fn a_human_reopening_a_thread_with_only_a_sent_reply_stays_pending() {
    let replied = json!({
        "completed": true, "completed_by": "agent",
        "replies": [reply("r1", reviewer(6), Some(1))],
    });
    let mut comment = parsed(thread("c", replied));
    assert!(set_completed(&mut comment, &human(5), false));
    assert_eq!(state(&comment), json!([true, "agent", 5]));
}

#[test]
fn any_human_completing_again_drops_a_pending_reopening() {
    for by in [json!({"human": reviewer(5)}), json!("agent"), json!(null)] {
        let mut comment = completed_by(by.clone());
        let before = state(&comment);
        set_completed(&mut comment, &human(6), false);
        assert!(set_completed(&mut comment, &human(7), true));
        // As before the reopening: reviewer 7 doesn't become the one who completed it.
        assert_eq!(state(&comment), before, "{by}");
        // Agents never saw it open, so the version they hold still works.
        assert_eq!(versions(&comment), (5, 7));
        assert_eq!(will_reopen(&comment), []);
    }
}

#[test]
fn a_human_completing_an_open_thread_is_visible_at_once() {
    let mut comment = sent(json!({}));
    edit_text(&mut comment, "edited");
    assert_eq!(versions(&comment), (5, 6));
    assert!(set_completed(&mut comment, &human(6), true));
    assert_eq!(state(&comment), json!([true, 6, null]));
    assert_eq!(versions(&comment), (7, 7));
    assert!(!set_completed(&mut comment, &human(5), true));
    assert_eq!(state(&comment), json!([true, 6, null]));
}

#[test]
fn an_agent_resolves_an_open_thread_at_once() {
    let mut comment = sent(json!({}));
    assert!(set_completed(&mut comment, &CompletedBy::Agent, true));
    assert_eq!(state(&comment), json!([true, "agent", null]));
    assert_eq!(versions(&comment), (6, 6));
}

#[test]
fn an_agent_resolving_a_completed_thread_takes_it_over_and_keeps_a_pending_reopening() {
    for by in [json!({"human": reviewer(5)}), json!(null)] {
        let mut comment = completed_by(by.clone());
        set_completed(&mut comment, &human(6), false);
        assert!(set_completed(&mut comment, &CompletedBy::Agent, true));
        assert_eq!(state(&comment), json!([true, "agent", 6]), "{by}");
        assert_eq!(versions(&comment), (7, 7));
        assert_eq!(will_reopen(&comment), [(6, true)]);
    }
}

/// A new version here would tell the agent that something it can't see had changed.
#[test]
fn an_agent_resolving_what_an_agent_completed_changes_nothing() {
    let mut comment = completed_by(json!("agent"));
    set_completed(&mut comment, &human(6), false);
    assert!(!set_completed(&mut comment, &CompletedBy::Agent, true));
    assert_eq!(state(&comment), json!([true, "agent", 6]));
    assert_eq!(versions(&comment), (5, 6));
}

#[test]
fn an_agent_reopening_a_thread_drops_a_pending_reopening() {
    for by in [json!({"human": reviewer(5)}), json!("agent")] {
        let mut comment = completed_by(by.clone());
        set_completed(&mut comment, &human(6), false);
        assert!(set_completed(&mut comment, &CompletedBy::Agent, false));
        assert_eq!(state(&comment), json!([false, null, null]), "{by}");
        assert_eq!(versions(&comment), (7, 7));
        assert!(!set_completed(&mut comment, &CompletedBy::Agent, false));
        assert_eq!(versions(&comment), (7, 7));
    }
}

/// `comment` after reviewer 6 added a reply without submitting it.
fn with_draft_reply(mut comment: ReviewComment) -> ReviewComment {
    let new = serde_json::from_value(reply("r1", reviewer(6), None)).unwrap();
    comment.replies.push(new);
    mark_unsent_change(&mut comment);
    comment
}

#[test]
fn submitting_unsent_feedback_opens_a_thread_unless_a_human_completed_it() {
    for (by, reopens) in [
        (json!("agent"), true),
        (json!(null), true),
        (json!({"human": reviewer(5)}), false),
    ] {
        let mut edited = completed_by(by.clone());
        edit_text(&mut edited, "edited");
        let replied = with_draft_reply(completed_by(by.clone()));
        for (mut comment, user) in [(edited, 5), (replied, 6)] {
            assert_eq!(will_reopen(&comment), [(user, reopens)], "{by}");
            let before = state(&comment);
            assert!(send_changes(&mut comment, user, 2));
            let after = if reopens {
                json!([false, null, null])
            } else {
                before
            };
            assert_eq!(state(&comment), after, "{by}");
            assert_eq!(comment.reopened_in, reopens.then_some(2), "{by}");
            assert_eq!(versions(&comment), (7, 7));
            assert_eq!(unsent_changes(&comment), []);
        }
    }
}

#[test]
fn submitting_a_reopening_opens_the_thread_whoever_completed_it() {
    for by in [json!({"human": reviewer(5)}), json!("agent"), json!(null)] {
        let mut comment = completed_by(by.clone());
        set_completed(&mut comment, &human(6), false);
        // Someone who has nothing to submit there leaves it pending.
        assert!(!send_changes(&mut comment, 5, 2));
        assert_eq!(
            (state(&comment)[2].clone(), versions(&comment)),
            (json!(6), (5, 6))
        );
        assert!(send_changes(&mut comment, 6, 2));
        assert_eq!(state(&comment), json!([false, null, null]), "{by}");
        assert_eq!((comment.reopened_in, versions(&comment)), (Some(2), (7, 7)));
    }
}

/// The submit answers another reviewer's pending reopening only if it opens the thread itself.
#[test]
fn a_submit_settles_another_reviewers_reopening_only_by_opening_the_thread() {
    for (by, reopens) in [
        (json!("agent"), true),
        (json!(null), true),
        (json!({"human": reviewer(5)}), false),
    ] {
        let mut comment = completed_by(by.clone());
        set_completed(&mut comment, &human(7), false);
        let mut comment = with_draft_reply(comment);
        let pending = state(&comment);
        assert!(send_changes(&mut comment, 6, 2));
        if reopens {
            assert_eq!(state(&comment), json!([false, null, null]), "{by}");
            assert_eq!(unsent_changes(&comment), []);
        } else {
            assert_eq!(state(&comment), pending, "{by}");
            assert_eq!(will_reopen(&comment), [(7, true)]);
        }
    }
}

#[test]
fn a_submit_sends_the_newest_text_and_only_the_reviewers_own_replies() {
    let mut comment = sent(json!({
        "replies": [reply("r1", reviewer(5), None), reply("r2", reviewer(6), None)],
    }));
    edit_text(&mut comment, "edited");
    assert!(send_changes(&mut comment, 5, 3));
    let after = comment.sent.clone().unwrap();
    assert_eq!(
        (after.content_version, after.body),
        (comment.content_version, None)
    );
    assert_eq!((after.first, after.last), (1, 3));
    assert_eq!(sent_text(&comment), Some("edited"));
    let replies: Vec<_> = comment.replies.iter().map(|reply| reply.sent).collect();
    assert_eq!(replies, [Some(3), None]);
    assert!(!send_changes(&mut comment, 5, 4));
}

/// Agents read a thread for the first time after this, so to them it isn't a reopened one.
#[test]
fn a_submit_doesnt_call_a_new_thread_reopened() {
    let mut comment = with_draft_reply(parsed(thread("c", json!({"completed": true}))));
    assert!(send_changes(&mut comment, 6, 2));
    assert_eq!((comment.completed, comment.reopened_in), (false, None));
}

#[test]
fn an_edit_keeps_the_sent_text_until_the_text_is_the_same_again() {
    let mut comment = sent(json!({}));
    for (n, text) in ["first edit", "second edit"].into_iter().enumerate() {
        edit_text(&mut comment, text);
        assert_eq!(comment.body, text);
        assert_eq!(sent_text(&comment), Some("body of c"));
        assert_eq!(versions(&comment), (5, 6 + n as u64));
    }
    let unsent = comment.sent.clone().unwrap();
    assert_eq!((comment.content_version, unsent.content_version), (4, 2));
    assert!(unsent.body.is_some());

    edit_text(&mut comment, "body of c");
    let restored = comment.sent.clone().unwrap();
    assert_eq!((comment.content_version, restored.content_version), (5, 5));
    assert_eq!(restored.body, None);
    assert_eq!((restored.first, restored.last), (1, 1));
    assert_eq!(sent_text(&comment), Some("body of c"));
    assert_eq!(versions(&comment), (5, 8));
    assert_eq!(unsent_changes(&comment), []);
}

#[test]
fn a_comment_that_was_never_sent_has_no_text_for_agents() {
    let mut comment = parsed(thread("c", json!({})));
    edit_text(&mut comment, "edited");
    assert_eq!((sent_text(&comment), &comment.sent), (None, &None));
}

#[test]
fn a_visible_change_gives_agents_a_new_version_after_unsent_ones() {
    let mut comment = sent(json!({"replies": [reply("r1", agent(), None)]}));
    assert_eq!(versions(&comment), (5, 5));
    mark_unsent_change(&mut comment);
    mark_unsent_change(&mut comment);
    assert_eq!(versions(&comment), (5, 7));
    mark_visible_change(&mut comment);
    assert_eq!(versions(&comment), (8, 8));
    assert_eq!(comment.agent_version, None);
}

/// Agents are told who still held something back at a submit, not who starts writing after it.
#[test]
fn a_submit_records_who_else_has_unsent_changes() {
    let mut comment = with_draft_reply(sent(json!({})));
    edit_text(&mut comment, "edited");
    assert_eq!(comment.unsubmitted_by, [""; 0]);
    assert!(send_changes(&mut comment, 5, 2));
    assert_eq!(comment.unsubmitted_by, ["user6"]);
    edit_text(&mut comment, "edited again");
    assert_eq!(comment.unsubmitted_by, ["user6"]);
    assert!(send_changes(&mut comment, 6, 3));
    assert_eq!(comment.unsubmitted_by, ["user5"]);
    assert!(send_changes(&mut comment, 5, 4));
    assert_eq!(comment.unsubmitted_by, [""; 0]);
}

/// Nothing a reviewer wrote is missing from a thread that they only reopened.
#[test]
fn a_pending_reopening_alone_names_nobody() {
    let mut comment = completed_by(json!({"human": reviewer(5)}));
    assert!(set_completed(&mut comment, &human(6), false));
    edit_text(&mut comment, "edited");
    assert!(send_changes(&mut comment, 5, 2));
    assert_eq!(state(&comment), json!([true, 5, 6]));
    assert_eq!(unsent_changes(&comment).len(), 1);
    assert_eq!(comment.unsubmitted_by, [""; 0]);
    // Cancelled, and submitted in again.
    assert!(set_completed(&mut comment, &human(6), true));
    assert_eq!(comment.unsubmitted_by, [""; 0]);
    edit_text(&mut comment, "edited again");
    assert!(send_changes(&mut comment, 5, 3));
    assert_eq!(comment.unsubmitted_by, [""; 0]);
}

#[test]
fn a_reply_to_another_reviewers_draft_names_that_reviewer() {
    let mut comment = with_draft_reply(parsed(thread("c", json!({}))));
    assert!(send_changes(&mut comment, 6, 2));
    assert_eq!(comment.unsubmitted_by, ["user5"]);
    assert_eq!(sent_text(&comment), None);
}
