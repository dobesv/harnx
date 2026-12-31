// SPDX-License-Identifier: MIT OR Apache-2.0

//! The parts of a prompt around the feedback itself: which review it's about, how to read all of
//! it, and how to answer.

use crate::{
    model::ReviewTarget,
    reviews::{
        feedback::{retrieval_args, retrieval_notice},
        model::ReviewDoc,
        projection::MACHINE_BYTES,
    },
};
use serde_json::Value;

/// A frame may take this much before it says less about the plan.
const ROOMY_BYTES: usize = MACHINE_BYTES / 4;
/// How much of the end of a plan URL to show when all of it doesn't fit.
const URL_END_BYTES: usize = 200;

#[derive(Debug)]
pub(super) struct Frame {
    pub head: String,
    pub instructions: String,
}

/// How often a prompt gives the URL of its plan. The page's address has it in it as well. An
/// agent chooses the names in it, and nothing limits their length, so repeating it can use up the
/// whole prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlanNaming {
    Everywhere,
    /// Only in the arguments for `reviews_feedback`.
    Once,
    Never,
}

/// What `reviews_reply` and `reviews_resolve` need, after the words naming the review.
fn answering(named: &str) -> String {
    format!(
        "\nAnswer a comment with reviews_reply, or mark it done with reviews_resolve, passing \
         {named}, and the comment's comment_id and version.\n"
    )
}

pub(super) fn commit_instructions(repo_id: u64, head_sha: &str, generation: &str) -> String {
    answering(&format!(
        "repo_id {repo_id}, head_sha {head_sha}, generation {generation}"
    ))
}

impl Frame {
    /// For a pushed head. `None` for a document without a repository.
    pub(super) fn commit(review: &ReviewDoc, revision: u64, repo_id: u64) -> Option<Self> {
        let args = retrieval_args(review, revision);
        let head_sha = args["head_sha"].as_str()?;
        let repo = &review.repository.as_ref()?.name;
        let (generation, notice) = (&review.generation, retrieval_notice(&args));
        Some(Self {
            head: format!(
                "Review submitted for {}/{} @ {head_sha}\n{}\n\nrepo_id: {repo_id}\nhead_sha: {head_sha}\ngeneration: {generation}\nrevision: {revision}\n{notice}",
                repo.owner, repo.name, review.url
            ),
            instructions: commit_instructions(repo_id, head_sha, generation),
        })
    }

    pub(super) fn plan(
        review: &ReviewDoc,
        revision: u64,
        plan_url: &str,
        naming: PlanNaming,
    ) -> Self {
        let generation = &review.generation;
        let mut args = retrieval_args(review, revision);
        let head = match naming {
            PlanNaming::Everywhere => format!(
                "Plan review submitted for {plan_url}\n{}\n\nplan_url: {plan_url}",
                review.url
            ),
            PlanNaming::Once => "Plan review submitted. To save room, only the \
                 reviews_feedback arguments below have the plan_url.\n"
                .to_owned(),
            PlanNaming::Never => {
                forget_plan_url(&mut args);
                format!(
                    "Plan review submitted. The plan_url is too long for this prompt; it ends in \
                     {}. Add the plan_url that you linked to the reviews_feedback arguments below.\n",
                    url_end(plan_url)
                )
            }
        };
        let named = match naming {
            PlanNaming::Everywhere => format!("plan_url {plan_url}, generation {generation}"),
            PlanNaming::Once => format!("the same plan_url, generation {generation}"),
            PlanNaming::Never => format!("the plan_url that you linked, generation {generation}"),
        };
        Self {
            head: format!(
                "{head}\ngeneration: {generation}\nrevision: {revision}\n{}",
                retrieval_notice(&args)
            ),
            instructions: answering(&named),
        }
    }

    /// The first [`PlanNaming`] that leaves most of the prompt to the feedback.
    pub(super) fn roomy_plan(review: &ReviewDoc, revision: u64, plan_url: &str) -> Self {
        let frame = |naming| Self::plan(review, revision, plan_url, naming);
        let roomy = [PlanNaming::Everywhere, PlanNaming::Once].into_iter();
        let mut roomy = roomy.map(frame);
        roomy
            .find(|frame| frame.bytes() <= ROOMY_BYTES)
            .unwrap_or_else(|| frame(PlanNaming::Never))
    }

    /// [`Self::plan`] for a review of a plan, with its URL only once.
    pub(super) fn brief_plan(review: &ReviewDoc, revision: u64) -> Option<Self> {
        let ReviewTarget::Plan { plan_url } = &review.target else {
            return None;
        };
        Some(Self::plan(review, revision, plan_url, PlanNaming::Once))
    }

    pub(super) fn bytes(&self) -> usize {
        self.head.len() + self.instructions.len()
    }
}

fn forget_plan_url(args: &mut Value) {
    if let Some(args) = args.as_object_mut() {
        args.remove("plan_url");
    }
}

fn url_end(url: &str) -> &str {
    let mut start = url.len().saturating_sub(URL_END_BYTES);
    while !url.is_char_boundary(start) {
        start += 1;
    }
    &url[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_a_url_starts_at_a_whole_character() {
        assert_eq!(url_end("short"), "short");
        let end = url_end(&format!("{}x", "é".repeat(URL_END_BYTES))).to_owned();
        assert_eq!(end.len(), URL_END_BYTES - 1);
        assert!(end.starts_with('é') && end.ends_with('x'));
    }
}
