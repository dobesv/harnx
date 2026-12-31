// SPDX-License-Identifier: MIT OR Apache-2.0

//! The submit history of a review: who submitted what, and which submission sent each message.
//!
//! Submissions are numbered by `ReviewDoc::submits`. Records upgraded from the ready selections
//! that came before can hold several submissions with the same number, one per reviewer. A reply
//! in such a record can also carry the number of a submission its author never made: agents read
//! it when the comment's author submitted.

use super::model::{ReviewAuthor, ReviewComment, ReviewDoc};
use crate::error::{Error, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) mod changes;
pub(crate) mod range;
pub(crate) mod unsent;
pub(crate) mod upgrade;

/// Everything reviewers submitted. Entries are never removed; when the record is full, the write
/// is refused instead.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReviewLedger {
    /// Oldest first.
    pub submissions: Vec<ReviewSubmission>,
    pub deleted: Vec<DeletedThread>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReviewSubmission {
    pub number: u64,
    /// Compared by `github_user_id`; the login is the one at the time.
    pub author: ReviewAuthor,
    pub verdict: ReviewVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// How many threads it sent.
    pub threads: u32,
    /// Unknown for upgraded records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_at: Option<DateTime<Utc>>,
    /// The plan text an approval was given for. Unknown for upgraded records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_version: Option<String>,
    /// Digests of the client's idempotency key and of the request it was used with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Comment,
    Approve,
    RequestChanges,
}
/// A thread that was sent and then deleted by its reviewer.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeletedThread {
    pub id: String,
    /// The last submission that sent anything in the thread.
    pub last_sent: u64,
}
/// The send state of a thread's original comment.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SentText {
    pub content_version: u64,
    /// The submission that first sent the comment.
    pub first: u64,
    /// The submission that sent its latest wording.
    pub last: u64,
    /// The text as last sent, kept only while the comment's current text differs from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletedBy {
    Human(ReviewAuthor),
    Agent,
}

/// Refuses a record that has both or neither of the ready selections and the ledger: nothing
/// says which of its comments agents may see.
pub(super) fn check_format(doc: &ReviewDoc) -> Result<()> {
    if doc.reviewers.is_some() == doc.ledger.is_some() {
        return Err(Error::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "review_unavailable",
            "stored review must have exactly one of `reviewers` and `ledger`",
        ));
    }
    Ok(())
}

/// The last submission that sent anything in the thread, or `None` if no human message in it was
/// ever sent. Agents can see the thread only if there is one.
pub(crate) fn last_sent(comment: &ReviewComment) -> Option<u64> {
    let replies = comment.replies.iter().filter_map(|reply| reply.sent);
    let original = comment.sent.as_ref().map(|sent| sent.last);
    replies.chain(original).chain(comment.reopened_in).max()
}

/// What to keep in the ledger when `comment` is deleted: nothing if it was never sent.
pub(crate) fn deleted_thread(comment: &ReviewComment) -> Option<DeletedThread> {
    Some(DeletedThread {
        id: comment.id.clone(),
        last_sent: last_sent(comment)?,
    })
}

/// Each reviewer's standing verdict, in user id order: the latest submission that approved or
/// requested changes, otherwise the latest comment.
pub(crate) fn standing_verdicts(ledger: &ReviewLedger) -> Vec<&ReviewSubmission> {
    let mut standing: BTreeMap<u64, &ReviewSubmission> = BTreeMap::new();
    let by_reviewer = ledger
        .submissions
        .iter()
        .filter_map(|submission| Some((submission.author.reviewer_id()?, submission)));
    for (reviewer, submission) in by_reviewer {
        let current = standing.entry(reviewer).or_insert(submission);
        if submission.verdict != ReviewVerdict::Comment || current.verdict == ReviewVerdict::Comment
        {
            *current = submission;
        }
    }
    standing.into_values().collect()
}

#[cfg(test)]
mod agent_text_tests;
#[cfg(test)]
mod feedback_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod write_tests;
