// SPDX-License-Identifier: MIT OR Apache-2.0

//! What agents get of a review's submit history.

use super::AgentThread;
use crate::reviews::{
    ledger::{standing_verdicts, ReviewLedger, ReviewSubmission, ReviewVerdict},
    model::ReviewAuthor,
    public_view::PublicSubmission,
};
use serde::Serialize;

#[derive(Clone, Debug)]
pub(crate) struct AgentHistory {
    /// Oldest first.
    pub(in crate::reviews) submissions: Vec<PublicSubmission>,
    pub standing: Vec<AgentVerdict>,
}

/// A reviewer's standing verdict.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct AgentVerdict {
    pub author: ReviewAuthor,
    pub verdict: ReviewVerdict,
    pub submission: u64,
    /// How many of the reviewer's submitted comments are open.
    pub open_threads: usize,
    /// The plan text an approval was given for, if that's known.
    #[serde(skip_serializing_if = "Option::is_none")]
    plan_version: Option<String>,
}

impl AgentHistory {
    /// Counts in `threads`, which hold only what was submitted.
    pub fn new(ledger: &ReviewLedger, threads: &[AgentThread]) -> Self {
        let standing = standing_verdicts(ledger).into_iter();
        Self {
            submissions: ledger.submissions.iter().map(Into::into).collect(),
            standing: standing
                .map(|submission| AgentVerdict {
                    author: submission.author.clone(),
                    verdict: submission.verdict,
                    submission: submission.number,
                    open_threads: open_threads(submission, threads),
                    plan_version: submission.plan_version.clone(),
                })
                .collect(),
        }
    }

    pub fn has_standing_approval(&self) -> bool {
        let mut standing = self.standing.iter();
        standing.any(|reviewer| reviewer.verdict == ReviewVerdict::Approve)
    }
}

fn open_threads(submission: &ReviewSubmission, threads: &[AgentThread]) -> usize {
    let Some(reviewer) = submission.author.reviewer_id() else {
        return 0;
    };
    let written = threads
        .iter()
        // Without a body the reviewer's comment is a draft that someone replied to.
        .filter(|thread| thread.author.owns(reviewer) && thread.body.is_some());
    written.filter(|thread| !thread.completed).count()
}
