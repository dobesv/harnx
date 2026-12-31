// SPDX-License-Identifier: MIT OR Apache-2.0

//! What browsers get of a stored review.

use super::{
    ledger::{last_sent, standing_verdicts, unsent, ReviewLedger, ReviewSubmission, ReviewVerdict},
    model::{CommentAnchor, ReviewAuthor, ReviewComment, ReviewDoc, ReviewReply, ReviewerReady},
};
use crate::model::{Repository, ReviewTarget};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::BTreeMap;

/// The response view of a stored document. It leaves out the submit count, idempotency records and
/// the plan access token. For a review with a ledger it shows what was submitted and what each
/// reviewer still has to submit, and `reviewers` is empty.
pub(super) fn public_review<S: serde::Serializer>(
    doc: &ReviewDoc,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Public<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        repository: &'a Option<Repository>,
        target: &'a ReviewTarget,
        generation: &'a str,
        url: &'a str,
        comments: Vec<PublicComment<'a>>,
        reviewers: &'a BTreeMap<u64, ReviewerReady>,
        created_at: &'a DateTime<Utc>,
        updated_at: &'a DateTime<Utc>,
        #[serde(flatten)]
        history: Option<PublicHistory<'a>>,
    }
    let ReviewDoc {
        repository,
        target,
        generation,
        url,
        comments,
        reviewers,
        created_at,
        updated_at,
        submits: _,
        idempotency: _,
        access_token: _,
        ledger,
    } = doc;
    let none_ready = BTreeMap::new();
    let reviewers = reviewers.as_ref().unwrap_or(&none_ready);
    let has_ledger = ledger.is_some();
    Public {
        repository,
        target,
        generation,
        url,
        comments: comments
            .iter()
            .map(|comment| public_comment(comment, has_ledger))
            .collect(),
        reviewers,
        created_at,
        updated_at,
        history: ledger.as_ref().map(PublicHistory::from),
    }
    .serialize(serializer)
}

#[derive(Serialize)]
struct PublicHistory<'a> {
    submissions: Vec<PublicSubmission>,
    standing: Vec<StandingVerdict<'a>>,
}
#[derive(Serialize)]
struct StandingVerdict<'a> {
    author: &'a ReviewAuthor,
    verdict: ReviewVerdict,
    submission: u64,
    plan_version: Option<&'a str>,
}
impl<'a> From<&'a ReviewLedger> for PublicHistory<'a> {
    fn from(ledger: &'a ReviewLedger) -> Self {
        let standing = standing_verdicts(ledger).into_iter();
        Self {
            submissions: ledger.submissions.iter().map(Into::into).collect(),
            standing: standing
                .map(|submission| StandingVerdict {
                    author: &submission.author,
                    verdict: submission.verdict,
                    submission: submission.number,
                    plan_version: submission.plan_version.as_deref(),
                })
                .collect(),
        }
    }
}

/// A submission without its idempotency digests. Agents get the same.
#[derive(Clone, Debug, Serialize)]
pub(super) struct PublicSubmission {
    pub number: u64,
    author: ReviewAuthor,
    verdict: ReviewVerdict,
    message: Option<String>,
    threads: u32,
    submitted_at: Option<DateTime<Utc>>,
}
impl From<&ReviewSubmission> for PublicSubmission {
    fn from(submission: &ReviewSubmission) -> Self {
        let ReviewSubmission {
            number,
            author,
            verdict,
            message,
            threads,
            submitted_at,
            // In the reviewer's standing verdict.
            plan_version: _,
            key: _,
            request: _,
        } = submission.clone();
        Self {
            number,
            author,
            verdict,
            message,
            threads,
            submitted_at,
        }
    }
}

#[derive(Serialize)]
struct PublicComment<'a> {
    id: &'a str,
    author: &'a ReviewAuthor,
    content_version: u64,
    version: u64,
    body: &'a str,
    anchor: &'a CommentAnchor,
    replies: Vec<PublicReply<'a>>,
    /// Reviewers see a reopening before it's submitted; agents don't.
    completed: bool,
    created_at: &'a DateTime<Utc>,
    updated_at: &'a DateTime<Utc>,
    #[serde(flatten)]
    send_state: Option<PublicSendState<'a>>,
}
#[derive(Serialize)]
struct PublicReply<'a> {
    id: &'a str,
    author: &'a ReviewAuthor,
    body: &'a str,
    created_at: &'a DateTime<Utc>,
}
/// Only in reviews with a ledger: in others, comments have no send state.
#[derive(Serialize)]
struct PublicSendState<'a> {
    /// Agents can see the thread.
    sent: bool,
    original_sent: bool,
    unsent: Vec<PublicUnsent<'a>>,
}
/// What one reviewer has to submit in a thread, and must send back to submit it.
#[derive(Serialize)]
struct PublicUnsent<'a> {
    author: &'a ReviewAuthor,
    content_version: Option<u64>,
    edited: bool,
    replies: Option<PublicUnsentReplies<'a>>,
    reopened: bool,
    will_reopen: bool,
}
#[derive(Serialize)]
struct PublicUnsentReplies<'a> {
    count: usize,
    last: &'a str,
}

// Names every stored field, here and in `public_reply`, so that a new one doesn't compile until
// someone decides whether browsers get it.
fn public_comment(comment: &ReviewComment, has_ledger: bool) -> PublicComment<'_> {
    let ReviewComment {
        id,
        author,
        content_version,
        version,
        body,
        anchor,
        replies,
        completed,
        created_at,
        updated_at,
        reopened_by,
        // Shown as `send_state`.
        sent: _,
        reopened_in: _,
        completed_by: _,
        agent_version: _,
        unsubmitted_by: _,
    } = comment;
    PublicComment {
        id,
        author,
        content_version: *content_version,
        version: *version,
        body,
        anchor,
        replies: replies.iter().map(public_reply).collect(),
        completed: *completed && reopened_by.is_none(),
        created_at,
        updated_at,
        send_state: has_ledger.then(|| send_state(comment)),
    }
}

fn public_reply(reply: &ReviewReply) -> PublicReply<'_> {
    let ReviewReply {
        id,
        author,
        body,
        created_at,
        sent: _,
    } = reply;
    PublicReply {
        id,
        author,
        body,
        created_at,
    }
}

fn send_state(comment: &ReviewComment) -> PublicSendState<'_> {
    let unsent = unsent::unsent_changes(comment).into_iter();
    PublicSendState {
        sent: last_sent(comment).is_some(),
        original_sent: comment.sent.is_some(),
        unsent: unsent.map(PublicUnsent::from).collect(),
    }
}

impl<'a> From<unsent::UnsentChanges<'a>> for PublicUnsent<'a> {
    fn from(changes: unsent::UnsentChanges<'a>) -> Self {
        let unsent::UnsentChanges {
            author,
            content_version,
            edited,
            replies,
            reopened,
            will_reopen,
        } = changes;
        Self {
            author,
            content_version,
            edited,
            replies: replies.map(|replies| PublicUnsentReplies {
                count: replies.count,
                last: replies.last,
            }),
            reopened,
            will_reopen,
        }
    }
}
