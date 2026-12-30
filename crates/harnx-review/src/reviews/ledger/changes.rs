// SPDX-License-Identifier: MIT OR Apache-2.0

//! How one change by a reviewer or an agent alters a thread of a review with a ledger. Other
//! reviews use only [`mark_visible_change`].
//!
//! A stored thread keeps two versions. `version` counts every change, and browsers check their
//! requests against it. Agents get `agent_view::version_for_agents`, which stays put while a
//! reviewer's change is unsent, so their next request isn't refused for something they can't see.

use super::{last_sent, CompletedBy};
use crate::reviews::model::ReviewComment;
use chrono::Utc;

/// Raises the version for a change that agents can see.
pub(crate) fn mark_visible_change(comment: &mut ReviewComment) {
    comment.version += 1;
    comment.agent_version = None;
    comment.updated_at = Utc::now();
}

/// Raises the version for a change that agents can't see until it's submitted.
pub(crate) fn mark_unsent_change(comment: &mut ReviewComment) {
    comment.agent_version.get_or_insert(comment.version);
    comment.version += 1;
    comment.updated_at = Utc::now();
}

/// Changes the comment's text, keeping what agents last read. Going back to that text leaves
/// nothing to send. The caller checks that the text differs.
pub(crate) fn edit_text(comment: &mut ReviewComment, text: &str) {
    let replaced = std::mem::replace(&mut comment.body, text.to_owned());
    comment.content_version += 1;
    if let Some(sent) = &mut comment.sent {
        let as_sent = sent.body.take().unwrap_or(replaced);
        if as_sent == text {
            sent.content_version = comment.content_version;
        } else {
            sent.body = Some(as_sent);
        }
    }
    mark_unsent_change(comment);
}

/// Completes or opens the thread. Returns whether that changed anything.
pub(crate) fn set_completed(comment: &mut ReviewComment, by: &CompletedBy, to: bool) -> bool {
    if to {
        complete_thread(comment, by)
    } else {
        reopen_thread(comment, by)
    }
}

/// A human completing again only cancels the pending reopening, so the thread goes back to what it
/// was before, including who completed it.
///
/// An agent takes over what a human or someone unknown completed. A pending reopening stays then:
/// the agent hasn't seen it, so this can't answer it.
fn complete_thread(comment: &mut ReviewComment, by: &CompletedBy) -> bool {
    let by_human = matches!(by, CompletedBy::Human(_));
    if by_human && comment.reopened_by.take().is_some() {
        // Agents never saw it open, so for them nothing changes.
        mark_unsent_change(comment);
        return true;
    }
    if comment.completed && (by_human || comment.completed_by == Some(CompletedBy::Agent)) {
        return false;
    }
    comment.completed = true;
    comment.completed_by = Some(by.clone());
    mark_visible_change(comment);
    true
}

/// A human's reopening waits for their submit if agents can see the thread.
fn reopen_thread(comment: &mut ReviewComment, by: &CompletedBy) -> bool {
    if !comment.completed {
        return false;
    }
    match by {
        CompletedBy::Human(reviewer) if last_sent(comment).is_some() => {
            // Reviewers already see it open once anyone has reopened it.
            if comment.reopened_by.is_some() {
                return false;
            }
            comment.reopened_by = Some(reviewer.clone());
            mark_unsent_change(comment);
        }
        _ => {
            comment.completed = false;
            comment.completed_by = None;
            comment.reopened_by = None;
            mark_visible_change(comment);
        }
    }
    true
}

#[cfg(test)]
mod tests;
