// SPDX-License-Identifier: MIT OR Apache-2.0

//! Gives a review stored before the ledger existed one, from its reviewers' ready selections.

use super::{ReviewLedger, ReviewSubmission, ReviewVerdict, SentText};
use crate::reviews::{
    agent_view::selected_comments,
    model::{ReviewComment, ReviewDoc, ReviewerReady},
};
use std::collections::BTreeSet;

/// `doc` with a ledger. A review that has one is returned as it is.
///
/// The result depends only on `doc`, so replicas that upgrade the same record before either saves
/// it agree. Everything gets the current submit count as its number: the count doesn't change, so
/// nobody waiting for a submission is woken.
pub(crate) fn upgrade(mut doc: ReviewDoc) -> ReviewDoc {
    if doc.ledger.is_some() {
        return doc;
    }
    let Some(reviewers) = doc.reviewers.take() else {
        return doc;
    };
    let number = doc.submits;
    let mut submissions = Vec::new();
    let mut sent = BTreeSet::new();
    for ready in reviewers.into_values() {
        // A selection that no longer matches the comments was withdrawn, for agents too.
        if let Some(selected) = selected_comments(&doc, &ready) {
            sent.extend(selected.into_iter().map(|comment| comment.id.clone()));
            submissions.push(submission(ready, number));
        }
    }
    for comment in &mut doc.comments {
        if sent.contains(&comment.id) {
            mark_sent(comment, number);
        }
    }
    doc.ledger = Some(ReviewLedger {
        submissions,
        deleted: Vec::new(),
    });
    doc
}

fn submission(ready: ReviewerReady, number: u64) -> ReviewSubmission {
    let verdict = if ready.selected.is_empty() {
        ReviewVerdict::Approve
    } else {
        ReviewVerdict::Comment
    };
    ReviewSubmission {
        number,
        author: ready.author,
        verdict,
        message: None,
        // A submit selects at most 300 comments.
        threads: u32::try_from(ready.selected.len()).unwrap_or(u32::MAX),
        submitted_at: None,
        plan_version: None,
        key: None,
        request: None,
    }
}

/// Agents could read the comment and every reply in it.
fn mark_sent(comment: &mut ReviewComment, number: u64) {
    comment.sent = Some(SentText {
        content_version: comment.content_version,
        first: number,
        last: number,
        body: None,
    });
    for reply in &mut comment.replies {
        reply.sent = reply.author.reviewer_id().map(|_| number);
    }
}

#[cfg(test)]
mod tests;
