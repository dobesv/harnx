// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a submit is checked against in the stored review. None of this changes the review.

use super::{SubmissionRequest, SubmitCall};
use crate::{
    auth::BrowserActor,
    error::{Error, Result},
    model::ReviewTarget,
    reviews::{
        digest,
        ledger::{
            standing_verdicts,
            unsent::{unsent_changes, UnsentChanges},
            ReviewSubmission, ReviewVerdict,
        },
        model::{ReviewAuthor, ReviewComment, ReviewDoc},
        validation,
    },
};
use axum::http::StatusCode;
use std::collections::BTreeMap;

const SUBMISSION_CHANGED: Error = Error::new(
    StatusCode::CONFLICT,
    "submission_changed",
    "your unsubmitted feedback or latest submission changed after this page loaded it; nothing was submitted, so check the changes and confirm",
);
pub(super) const NOTHING_TO_SUBMIT: Error = Error::new(
    StatusCode::UNPROCESSABLE_ENTITY,
    "nothing_to_submit",
    "nothing to submit; add a comment or a message",
);
pub(super) const KEY_REUSED: Error = Error::new(
    StatusCode::UNPROCESSABLE_ENTITY,
    "idempotency_key_reused",
    "this key already submitted another verdict or message; reload the review to see that submission",
);

/// A submit whose own fields are valid.
pub(super) struct CheckedSubmit<'a> {
    pub author: ReviewAuthor,
    pub user: u64,
    pub request: &'a SubmissionRequest,
    pub message: Option<&'a str>,
    /// The plan text an approval is for. `None` for other verdicts and targets.
    pub plan_version: Option<&'a str>,
    /// Digest of the reviewer's id and key. Logins can change.
    pub key: String,
    /// Digest of what makes a retry the same request. `expected` isn't part of it: a page that
    /// retries may have learned more since.
    pub digest: String,
}

impl<'a> SubmitCall<'a> {
    /// Checks what doesn't depend on the stored review.
    pub(super) fn checked(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
    ) -> Result<CheckedSubmit<'a>> {
        let request = self.request;
        let key = self
            .key
            .ok_or(Error::invalid("Idempotency-Key header is required"))?;
        let message = Some(request.message.as_str()).filter(|message| !message.trim().is_empty());
        if message.is_some_and(|message| message.len() > validation::BODY_BYTES) {
            return Err(Error::limit(
                "review message exceeds 16 KiB; nothing was submitted, so shorten the message",
            ));
        }
        let threads = &request.expected.threads;
        if threads.len() > validation::COMMENTS {
            return Err(Error::invalid("expected.threads has more than 300 threads"));
        }
        let ids: BTreeMap<&str, ()> = threads.iter().map(|t| (t.id.as_str(), ())).collect();
        if ids.len() != threads.len() {
            return Err(Error::invalid("expected.threads names a thread twice"));
        }
        let approves_plan = request.verdict == ReviewVerdict::Approve
            && matches!(target, ReviewTarget::Plan { .. });
        let user = actor.github_user_id;
        Ok(CheckedSubmit {
            author: actor.into(),
            user,
            request,
            message,
            plan_version: (request.expected.plan_version.as_deref()).filter(|_| approves_plan),
            key: digest(&("submission", user, key))?,
            digest: digest(&(request.verdict, message))?,
        })
    }
}

impl<'a> CheckedSubmit<'a> {
    /// Refuses the submit if it would send something the reviewer hasn't seen, or not send
    /// something they have.
    pub fn check_expected(&self, doc: &ReviewDoc) -> Result<()> {
        let expected = &self.request.expected;
        let mine = submissions(doc).filter(|made| made.author.owns(self.user));
        let last = mine.last().map(|made| made.number);
        let mut seen: BTreeMap<&str, ThreadState> = expected
            .threads
            .iter()
            .map(|thread| (thread.id.as_str(), ThreadState::expected(thread)))
            .collect();
        let same = doc.comments.iter().all(|comment| {
            let seen = seen.remove(comment.id.as_str()).unwrap_or_default();
            let now = self.unsent_in(comment).as_ref().map(ThreadState::stored);
            now.unwrap_or_default().is_acknowledged_by(&seen)
        });
        // The rest are gone. Only their author can delete a comment, so one that isn't the
        // reviewer's was deleted by someone else, which needs no confirmation.
        let deleted = expected.threads.iter().any(|thread| {
            thread.own
                && seen
                    .get(thread.id.as_str())
                    .is_some_and(|seen| *seen != ThreadState::default())
        });
        if last != expected.last_submission || !same || deleted {
            return Err(SUBMISSION_CHANGED);
        }
        Ok(())
    }

    pub fn has_unsent(&self, doc: &ReviewDoc) -> bool {
        doc.comments.iter().any(|c| self.unsent_in(c).is_some())
    }

    fn unsent_in<'c>(&self, comment: &'c ReviewComment) -> Option<UnsentChanges<'c>> {
        let mut changes = unsent_changes(comment).into_iter();
        changes.find(|change| change.author.owns(self.user))
    }

    /// The reviewer's approval of what they are approving now, if it stands.
    pub fn standing_approval<'d>(&self, doc: &'d ReviewDoc) -> Option<&'d ReviewSubmission> {
        let standing = standing_verdicts(doc.ledger.as_ref()?).into_iter();
        let mut approvals = standing.filter(|made| made.verdict == ReviewVerdict::Approve);
        approvals.find(|made| {
            made.author.owns(self.user) && made.plan_version.as_deref() == self.plan_version
        })
    }
}

pub(super) fn submissions(doc: &ReviewDoc) -> impl Iterator<Item = &ReviewSubmission> {
    doc.ledger.iter().flat_map(|ledger| &ledger.submissions)
}

/// One reviewer's unsent changes in a thread, as stored or as the page last showed them.
#[derive(Default, PartialEq)]
struct ThreadState<'a> {
    content_version: Option<u64>,
    /// How many, and the id of the newest.
    replies: Option<(usize, &'a str)>,
    reopened: bool,
}
impl<'a> ThreadState<'a> {
    fn expected(thread: &'a super::ExpectedThread) -> Self {
        let replies = thread.replies.as_ref();
        Self {
            content_version: thread.content_version,
            replies: replies.map(|replies| (replies.count, replies.last.as_str())),
            reopened: thread.reopened,
        }
    }
    fn stored(changes: &UnsentChanges<'a>) -> Self {
        Self {
            content_version: changes.content_version,
            replies: changes.replies.map(|replies| (replies.count, replies.last)),
            reopened: changes.reopened,
        }
    }
    /// A reopening that is gone was settled by someone else, which needs no confirmation.
    fn is_acknowledged_by(&self, seen: &Self) -> bool {
        self.content_version == seen.content_version
            && self.replies == seen.replies
            && (seen.reopened || !self.reopened)
    }
}
