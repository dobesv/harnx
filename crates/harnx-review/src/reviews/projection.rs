// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    agent_view::agent_view,
    model::{ReviewVersion, SubmittedReview},
    ReviewStore,
};
use crate::{
    error::Result,
    model::{Repository, ReviewTarget},
};

pub(crate) const MACHINE_BYTES: usize = 64 * 1024;
impl ReviewStore {
    // qual:api — Retain the public store projection API; bounded tool/HTTP reads use feedback::read_feedback.
    pub async fn submitted(
        &self,
        target: &ReviewTarget,
        repository: Repository,
        fallback_url: String,
    ) -> Result<SubmittedReview> {
        let (_, head_sha) = super::validation::pushed_parts(target)?;
        let version = self.read(target).await?;
        Ok(submitted_projection(
            version,
            repository,
            head_sha,
            fallback_url,
        ))
    }
}

/// The ready feedback in `version`, or an empty result when there is no review. Runs on a
/// document already in memory, so submit delivery can project the exact revision it committed.
pub(crate) fn submitted_projection(
    version: Option<ReviewVersion>,
    repository: Repository,
    head_sha: &str,
    fallback_url: String,
) -> SubmittedReview {
    let mut result = SubmittedReview {
        repo: repository,
        head_sha: head_sha.to_owned(),
        review_exists: version.is_some(),
        ready: false,
        reviewers: Vec::new(),
        comments: Vec::new(),
        url: fallback_url,
        generation: None,
    };
    if let Some(version) = version {
        let view = agent_view(&version.review);
        result.generation = Some(version.review.generation);
        result.url = version.review.url;
        result.reviewers = view.reviewers;
        result.comments = view.threads;
        result.ready = !result.reviewers.is_empty();
    }
    result
}
