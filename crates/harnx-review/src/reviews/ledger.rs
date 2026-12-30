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
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "used by the submission endpoint, which comes later"
    )
)]
// qual:test_helper — only tests call it so far; drop this with the attribute above.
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

/// What the submissions after some number sent.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SentRange<'a> {
    pub submissions: Vec<&'a ReviewSubmission>,
    /// In the order of `ReviewDoc::comments`.
    pub threads: Vec<SentThread<'a>>,
    /// How many threads were sent in the range and then deleted.
    pub deleted: usize,
}
/// A thread sent in the range. It names the comment instead of borrowing it, because the comment
/// can also hold text that wasn't sent.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SentThread<'a> {
    pub id: &'a str,
    /// What the range did to the original comment. `None` if it sent only replies or a reopening.
    pub original: Option<SentOriginal>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SentOriginal {
    New,
    Edited,
}

/// What was sent after submission `since`; everything if it's `None`. `Some(0)` differs from
/// that: submissions of upgraded records can have the number 0. `None` for a review without a
/// ledger.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "used by submission notifications, which come later"
    )
)]
// qual:test_helper — only tests call it so far; drop this with the attribute above.
pub(crate) fn sent_since(doc: &ReviewDoc, since: Option<u64>) -> Option<SentRange<'_>> {
    let ledger = doc.ledger.as_ref()?;
    let in_range = |number: u64| since.is_none_or(|since| number > since);
    let submissions = ledger.submissions.iter();
    let sent = doc
        .comments
        .iter()
        .filter(|comment| last_sent(comment).is_some_and(in_range));
    let deleted = ledger.deleted.iter();
    Some(SentRange {
        submissions: submissions.filter(|s| in_range(s.number)).collect(),
        threads: sent
            .map(|comment| SentThread {
                id: &comment.id,
                original: sent_original(comment.sent.as_ref(), in_range),
            })
            .collect(),
        deleted: deleted.filter(|thread| in_range(thread.last_sent)).count(),
    })
}

fn sent_original(sent: Option<&SentText>, in_range: impl Fn(u64) -> bool) -> Option<SentOriginal> {
    let sent = sent?;
    if in_range(sent.first) {
        return Some(SentOriginal::New);
    }
    in_range(sent.last).then_some(SentOriginal::Edited)
}

#[cfg(test)]
mod agent_text_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod write_tests;
