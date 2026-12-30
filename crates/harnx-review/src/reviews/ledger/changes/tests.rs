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

/// The submit itself comes later; this is what it will be told to do.
#[test]
fn submitting_unsent_feedback_opens_a_thread_unless_a_human_completed_it() {
    for (by, reopens) in [
        (json!("agent"), true),
        (json!(null), true),
        (json!({"human": reviewer(5)}), false),
    ] {
        let mut edited = completed_by(by.clone());
        edit_text(&mut edited, "edited");
        assert_eq!(will_reopen(&edited), [(5, reopens)], "{by}");
        let mut replied = completed_by(by.clone());
        let new = serde_json::from_value(reply("r1", reviewer(6), None)).unwrap();
        replied.replies.push(new);
        assert_eq!(will_reopen(&replied), [(6, reopens)], "{by}");
    }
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
