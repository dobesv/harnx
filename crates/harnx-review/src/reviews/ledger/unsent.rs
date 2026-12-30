// SPDX-License-Identifier: MIT OR Apache-2.0

//! What each reviewer changed in a thread and hasn't sent. Only for reviews with a ledger: in
//! others no message has a send state, so all of it would look unsent.

use crate::reviews::{
    ledger::CompletedBy,
    model::{ReviewAuthor, ReviewComment},
};

/// One reviewer's unsent changes in one thread.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct UnsentChanges<'a> {
    pub author: &'a ReviewAuthor,
    /// The original comment's current `content_version`, if it's the reviewer's and it is new or
    /// edited.
    pub content_version: Option<u64>,
    /// The original comment was sent with another text.
    pub edited: bool,
    pub replies: Option<UnsentReplies<'a>>,
    pub reopened: bool,
    /// Sending these changes opens the thread, which is stored as completed. Agents see it
    /// completed too, unless nothing in it was ever sent.
    pub will_reopen: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UnsentReplies<'a> {
    pub count: usize,
    /// Id of the newest one.
    pub last: &'a str,
}

/// One entry per reviewer in [`unsent_authors`].
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "used by the submission endpoint, which comes later"
    )
)]
// qual:test_helper — only tests call it so far; drop this with the attribute above.
pub(crate) fn unsent_changes(comment: &ReviewComment) -> Vec<UnsentChanges<'_>> {
    unsent_authors(comment)
        .into_iter()
        .map(|(id, author)| changes_by(comment, id, author))
        .collect()
}

/// Each reviewer with unsent changes and their user id: the comment's author first if its text
/// is unsent, then others in the order of their unsent replies, then whoever reopened the thread.
pub(crate) fn unsent_authors(comment: &ReviewComment) -> Vec<(u64, &ReviewAuthor)> {
    let original = original_unsent(comment).then_some(&comment.author);
    let repliers = comment
        .replies
        .iter()
        .filter(|reply| reply.sent.is_none())
        .map(|reply| &reply.author);
    let mut authors: Vec<(u64, &ReviewAuthor)> = Vec::new();
    for author in original
        .into_iter()
        .chain(repliers)
        .chain(&comment.reopened_by)
    {
        // Agent replies need no sending, so agents have no id here.
        match author.reviewer_id() {
            Some(id) if authors.iter().all(|(seen, _)| *seen != id) => authors.push((id, author)),
            _ => (),
        }
    }
    authors
}

/// Whether the original comment's current text was never sent.
fn original_unsent(comment: &ReviewComment) -> bool {
    comment.sent.as_ref().is_none_or(|sent| sent.body.is_some())
}

fn changes_by<'a>(
    comment: &'a ReviewComment,
    id: u64,
    author: &'a ReviewAuthor,
) -> UnsentChanges<'a> {
    let changed = original_unsent(comment) && comment.author.owns(id);
    let mut replies = comment
        .replies
        .iter()
        .filter(|reply| reply.sent.is_none() && reply.author.owns(id));
    let count = replies.clone().count();
    let reopened = comment.reopened_by.as_ref().is_some_and(|by| by.owns(id));
    // A human's completion stands until someone reopens it; new feedback overrides an agent's.
    let kept_completed = matches!(comment.completed_by, Some(CompletedBy::Human(_)));
    UnsentChanges {
        author,
        content_version: changed.then_some(comment.content_version),
        edited: changed && comment.sent.is_some(),
        replies: replies.next_back().map(|last| UnsentReplies {
            count,
            last: &last.id,
        }),
        reopened,
        will_reopen: comment.completed && (reopened || !kept_completed),
    }
}

#[cfg(test)]
mod tests;
