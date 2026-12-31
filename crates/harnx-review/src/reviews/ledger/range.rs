// SPDX-License-Identifier: MIT OR Apache-2.0

//! What some of a review's submissions sent, for telling agents about just those.

use super::{ReviewSubmission, SentText};
use crate::reviews::model::{ReviewComment, ReviewDoc};

/// The submissions numbered above `after`, up to and including `through`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SubmissionRange {
    /// `None` starts with the first one. `Some(0)` differs from that: submissions of upgraded
    /// records can have the number 0.
    pub after: Option<u64>,
    pub through: u64,
}

impl SubmissionRange {
    pub fn only(number: u64) -> Self {
        Self {
            after: number.checked_sub(1),
            through: number,
        }
    }

    pub fn contains(self, number: u64) -> bool {
        self.after.is_none_or(|after| number > after) && number <= self.through
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SentRange<'a> {
    /// Oldest first.
    pub submissions: Vec<&'a ReviewSubmission>,
    /// In the order of `ReviewDoc::comments`.
    pub threads: Vec<SentThread<'a>>,
    /// How many threads were last sent in the range and then deleted.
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

/// What the submissions in `range` sent. `None` for a review without a ledger.
pub(crate) fn sent_in_range(doc: &ReviewDoc, range: SubmissionRange) -> Option<SentRange<'_>> {
    let ledger = doc.ledger.as_ref()?;
    let submissions = ledger.submissions.iter();
    let sent = doc
        .comments
        .iter()
        .filter(|comment| sent_anything(comment, range));
    let deleted = ledger.deleted.iter();
    Some(SentRange {
        submissions: submissions.filter(|s| range.contains(s.number)).collect(),
        threads: sent
            .map(|comment| SentThread {
                id: &comment.id,
                original: sent_original(comment.sent.as_ref(), range),
            })
            .collect(),
        deleted: deleted
            .filter(|thread| range.contains(thread.last_sent))
            .count(),
    })
}

fn sent_anything(comment: &ReviewComment, range: SubmissionRange) -> bool {
    let replies = comment.replies.iter().filter_map(|reply| reply.sent);
    let original = comment.sent.iter().flat_map(|sent| [sent.first, sent.last]);
    let mut numbers = replies.chain(original).chain(comment.reopened_in);
    numbers.any(|number| range.contains(number))
}

fn sent_original(sent: Option<&SentText>, range: SubmissionRange) -> Option<SentOriginal> {
    let sent = sent?;
    if range.contains(sent.first) {
        return Some(SentOriginal::New);
    }
    range.contains(sent.last).then_some(SentOriginal::Edited)
}
