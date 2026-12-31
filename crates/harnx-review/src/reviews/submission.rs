// SPDX-License-Identifier: MIT OR Apache-2.0

//! Submitting a review that has a ledger: one request sends everything the reviewer hasn't sent
//! yet, with a verdict and an optional message, and tells the linked agents about it.

mod check;

use super::{
    ledger::{changes::send_changes, ReviewSubmission, ReviewVerdict},
    model::{ReviewDoc, ReviewVersion},
    public_view::PublicSubmission,
    ReviewStore,
};
use crate::{
    auth::BrowserActor,
    delivery::News,
    error::{Error, Result},
    model::ReviewTarget,
    plan_source::{PlanSource, PlanUrl},
};
use axum::http::StatusCode;
use check::CheckedSubmit;
use chrono::Utc;
use serde::{Deserialize, Serialize};

/// Body of `POST .../submissions`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SubmissionRequest {
    pub generation: String,
    pub verdict: ReviewVerdict,
    /// Blank means none.
    pub message: String,
    pub expected: ExpectedState,
}
/// What the reviewer has seen and means to submit. The submit is refused if there is more.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExpectedState {
    /// Number of the reviewer's latest submission.
    pub last_submission: Option<u64>,
    /// Version of the plan text on the page. Needed to approve a plan.
    #[serde(default)]
    pub plan_version: Option<String>,
    pub threads: Vec<ExpectedThread>,
}
/// The reviewer's own unsent changes in one thread, as the review response lists them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExpectedThread {
    pub id: String,
    /// The reviewer wrote the original comment, so nobody else can have deleted it.
    pub own: bool,
    pub content_version: Option<u64>,
    pub replies: Option<ExpectedReplies>,
    pub reopened: bool,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExpectedReplies {
    pub count: usize,
    pub last: String,
}

/// One submit request and what it's checked against.
pub(super) struct SubmitCall<'a> {
    /// The `Idempotency-Key` header, which is required.
    pub key: Option<&'a str>,
    pub request: &'a SubmissionRequest,
    /// Where to load the plan of a plan review from.
    pub plans: Option<&'a dyn PlanSource>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SubmitOutcome {
    Submitted,
    /// Nothing was new and the reviewer's approval of this version stands. Nothing was written.
    AlreadyApproved,
}
#[derive(Debug)]
pub(super) struct Submitted {
    pub version: ReviewVersion,
    pub outcome: SubmitOutcome,
    /// An earlier request with the same key made the submission.
    pub replayed: bool,
    /// The one just made, the original one of a replay, or the approval that stands.
    pub submission: PublicSubmission,
}

const NO_LEDGER: Error = Error::new(
    StatusCode::NOT_FOUND,
    "not_found",
    "this review doesn't take submissions; submit a selection of comments instead",
);
const PLAN_CHANGED: Error = Error::new(
    StatusCode::CONFLICT,
    "plan_changed",
    "the plan changed after this page loaded it; nothing was submitted, so reload the plan and confirm",
);

impl ReviewStore {
    /// Submits what `actor` hasn't submitted yet, or finds the submission that an earlier request
    /// with the same key made. Agents linked to a pushed or plan review are told in the background.
    ///
    /// That includes a replay. The first request may have been saved without anyone noticing: when
    /// the store can't confirm a write, the reviewer gets `review_unavailable` and agents get
    /// nothing. Sessions that already have the prompt don't get another. It's best
    /// effort for the others, see `Delivery::deliver_submission`.
    pub(super) async fn submit_unsent(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
        call: SubmitCall<'_>,
    ) -> Result<Submitted> {
        let submitted = self.save_submission(target, actor, call).await?;
        if matches!(submitted.outcome, SubmitOutcome::Submitted) {
            let news = News::Submission(submitted.submission.number);
            self.deliver_submitted(&submitted.version, news);
        }
        Ok(submitted)
    }

    async fn save_submission(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
        call: SubmitCall<'_>,
    ) -> Result<Submitted> {
        let generation = &call.request.generation;
        let current = self.require(target, generation).await?;
        if current.review.ledger.is_none() {
            return Err(NO_LEDGER);
        }
        let submit = call.checked(target, actor)?;
        // Before the plan is loaded, so a retried approval succeeds whatever happened to the plan.
        if submit.replayed(&current.review)?.is_some() {
            return submit.result(current, false);
        }
        if let Err(error) = submit.check_plan(target, call.plans).await {
            // The first request may have been saved while this one was loading the plan.
            let current = self.require(target, generation).await?;
            if submit.replayed(&current.review)?.is_none() {
                return Err(error);
            }
            return submit.result(current, false);
        }
        let (version, changed) = self
            .mutate_changed(target, generation, |doc, _| submit.apply(doc))
            .await?;
        submit.result(version, changed)
    }
}

impl CheckedSubmit<'_> {
    /// The submission that an earlier request with this key made.
    fn replayed<'d>(&self, doc: &'d ReviewDoc) -> Result<Option<&'d ReviewSubmission>> {
        let mut submissions = check::submissions(doc);
        let made = submissions.find(|made| made.key.as_ref() == Some(&self.key));
        if made.is_some_and(|made| made.request.as_ref() != Some(&self.digest)) {
            return Err(check::KEY_REUSED);
        }
        Ok(made)
    }

    /// An approval of a plan is for the text the reviewer saw, so that must still be the plan's text.
    /// A change after this check only makes the approval one of an earlier version.
    async fn check_plan(
        &self,
        target: &ReviewTarget,
        plans: Option<&dyn PlanSource>,
    ) -> Result<()> {
        let ReviewTarget::Plan { plan_url } = target else {
            return Ok(());
        };
        if self.request.verdict != ReviewVerdict::Approve {
            return Ok(());
        }
        let Some(seen) = self.plan_version else {
            return Err(Error::invalid(
                "approving a plan needs expected.plan_version",
            ));
        };
        let plans = plans.ok_or_else(Error::internal)?;
        let content = plans.load(&PlanUrl::parse(plan_url)?).await?;
        if content.version() != seen {
            return Err(PLAN_CHANGED);
        }
        Ok(())
    }

    /// Adds the submission to `doc`. Returns `false` if there is nothing to write: a replay, or an
    /// approval that already stands.
    fn apply(&self, doc: &mut ReviewDoc) -> Result<bool> {
        if self.replayed(doc)?.is_some() {
            return Ok(false);
        }
        self.check_expected(doc)?;
        if self.message.is_none() && !self.has_unsent(doc) {
            if self.request.verdict != ReviewVerdict::Approve {
                return Err(check::NOTHING_TO_SUBMIT);
            }
            if self.standing_approval(doc).is_some() {
                return Ok(false);
            }
        }
        let ledger = doc.ledger.as_mut().ok_or(NO_LEDGER)?;
        let number = doc.submits + 1;
        let mut threads = 0;
        for comment in &mut doc.comments {
            threads += u32::from(send_changes(comment, self.user, number));
        }
        ledger.submissions.push(ReviewSubmission {
            number,
            author: self.author.clone(),
            verdict: self.request.verdict,
            message: self.message.map(str::to_owned),
            threads,
            submitted_at: Some(Utc::now()),
            plan_version: self.plan_version.map(str::to_owned),
            key: Some(self.key.clone()),
            request: Some(self.digest.clone()),
        });
        doc.submits = number;
        Ok(true)
    }

    /// The answer once [`Self::apply`] returned `changed` for `version`.
    fn result(&self, version: ReviewVersion, changed: bool) -> Result<Submitted> {
        let doc = &version.review;
        let (submission, outcome) = match self.replayed(doc)? {
            Some(submission) => (submission, SubmitOutcome::Submitted),
            None => {
                let standing = self.standing_approval(doc).ok_or_else(Error::internal)?;
                (standing, SubmitOutcome::AlreadyApproved)
            }
        };
        Ok(Submitted {
            submission: submission.into(),
            outcome,
            replayed: !changed && matches!(outcome, SubmitOutcome::Submitted),
            version,
        })
    }
}
