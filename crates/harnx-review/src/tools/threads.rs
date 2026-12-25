// SPDX-License-Identifier: MIT OR Apache-2.0

//! `reply` and `resolve`: a linked session answering or completing a submitted comment.

use super::{specs, Caller, ReviewTools, COMMIT_ID_LEN, NOT_LINKED};
use crate::{
    error::{Error, Result},
    model::ReviewTarget,
    plan_source::PlanUrl,
    reviews::model::{AddReply, ReviewAuthor, ReviewVersion, SetCompleted},
};
use futures_util::future::OptionFuture;
use serde_json::{json, Value};

const BAD_HEAD_SHA: Error = Error::invalid("head_sha must be a 40-character commit id");

impl ReviewTools {
    /// The review target for a linked session, after checking the row and, for a pushed head,
    /// repository access.
    async fn linked(&self, caller: &Caller, thread: &specs::ThreadArgs) -> Result<ReviewTarget> {
        let review = thread.review().map_err(Error::invalid)?;
        let (target, _) = self
            .linked_review(caller, review, &thread.generation)
            .await?;
        Ok(target)
    }

    /// [`Self::linked`] for a review and generation given directly, also returning the stored
    /// review it checked. A standalone session's plan is renewed, so that it lasts as long as it
    /// is being answered.
    pub(super) async fn linked_review(
        &self,
        caller: &Caller,
        review: specs::ThreadReview<'_>,
        generation: &str,
    ) -> Result<(ReviewTarget, ReviewVersion)> {
        self.ready()?;
        let (target, head) = thread_target(review)?;
        let row = self
            .registrations
            .get_for(&target, &caller.storage_key)
            .await?
            .filter(|row| row.generation == generation)
            .ok_or(NOT_LINKED)?;
        let stored = self
            .store
            .read(&target)
            .await?
            .filter(|review| review.review.generation == row.generation)
            .ok_or(NOT_LINKED)?;
        // A session deleted and recreated under the same id is a different session.
        self.host
            .incarnation(&row.storage_key)
            .await?
            .filter(|created_at| *created_at == row.session_created_at)
            .ok_or(NOT_LINKED)?;
        OptionFuture::from(head.map(|(repo_id, head_sha)| async move {
            self.service
                .github
                .authorize_id_with_token(repo_id, Some(&head_sha), None)
                .await
        }))
        .await
        .transpose()?;
        if let Some(standalone) = &self.standalone {
            standalone.renew(&target).await;
        }
        Ok((target, stored))
    }

    pub(super) async fn reply(&self, caller: &Caller, args: specs::ReplyArgs) -> Result<Value> {
        let target = self.linked(caller, &args.thread).await?;
        let author = ReviewAuthor::Machine {
            principal: self.host.principal(caller),
        };
        let request = AddReply {
            generation: args.thread.generation,
            version: args.thread.version,
            body: args.body,
        };
        let review = self
            .store
            .reply_submitted(&target, &author, &args.thread.comment_id, &request, None)
            .await?;
        let version = review
            .review
            .comments
            .iter()
            .find(|comment| comment.id == args.thread.comment_id)
            .map(|comment| comment.version);
        Ok(json!({"ok": true, "version": version}))
    }

    pub(super) async fn resolve(&self, caller: &Caller, args: specs::ResolveArgs) -> Result<Value> {
        let target = self.linked(caller, &args.thread).await?;
        let request = SetCompleted {
            generation: args.thread.generation,
            version: args.thread.version,
            completed: args.completed,
        };
        let review = self
            .store
            .complete_submitted(&target, &args.thread.comment_id, &request)
            .await?;
        let version = review
            .review
            .comments
            .iter()
            .find(|comment| comment.id == args.thread.comment_id)
            .map(|comment| comment.version);
        Ok(json!({"ok": true, "version": version}))
    }
}

/// The review a thread names, and for a pushed head the repository and commit to authorize.
fn thread_target(review: specs::ThreadReview<'_>) -> Result<(ReviewTarget, Option<(u64, String)>)> {
    match review {
        specs::ThreadReview::Commit { repo_id, head_sha }
            if head_sha.len() == COMMIT_ID_LEN
                && head_sha.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            let head_sha = head_sha.to_ascii_lowercase();
            let target = ReviewTarget::Commit {
                repo_id,
                head_sha: head_sha.clone(),
            };
            Ok((target, Some((repo_id, head_sha))))
        }
        specs::ThreadReview::Commit { .. } => Err(BAD_HEAD_SHA),
        specs::ThreadReview::Plan { plan_url } => {
            let plan = PlanUrl::parse(plan_url)?;
            let target = ReviewTarget::Plan {
                plan_url: plan.to_string(),
            };
            Ok((target, None))
        }
    }
}
