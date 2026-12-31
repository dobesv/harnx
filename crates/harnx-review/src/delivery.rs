// SPDX-License-Identifier: MIT OR Apache-2.0

//! Submit delivery: when a reviewer submits a pushed or plan review, every session linked to that
//! review gets a user prompt. In a review with a ledger, the prompt has what that submission sent
//! ([`submission`]). In others, a submit that changes the reviewer's ready selection sends all the
//! submitted feedback.
//!
//! Each session is prompted the way any external harnx client prompts one: the text is appended
//! to the session's log under an admission id, then the session's worker is woken on its
//! activation subject. A session whose worker is gone keeps the prompt in its log until a worker
//! next picks the session up, as with any prompt. Delivery is best effort: failures are logged,
//! never retried, and never fail the submit.

use crate::{
    model::ReviewTarget,
    plan_source::PlanSource,
    reviews::{
        agent_view::{agent_view, AgentThread, SubmittedReview},
        feedback::{feedback_revision, retrieval_args, retrieval_notice},
        ledger::range::SubmissionRange,
        model::{AnchorLocation, ReviewAuthor, ReviewVersion},
        projection::{submitted_projection, MACHINE_BYTES},
        registrations::{Registration, Registrations, Route},
    },
};
use admission::{submission_admission_id, target_fields};
use frame::commit_instructions;
use harnx_session_delivery::{DeliveryOutcome, DeliveryRoute, DeliveryTarget, SessionDelivery};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, sync::Arc};

mod admission;
mod cut;
mod fence;
mod frame;
#[cfg(test)]
mod ordering_tests;
mod outbox;
mod plan;
mod plan_quote;
mod submission;
#[cfg(test)]
mod submission_tests;

pub(crate) use submission::submissions_text;

/// Prefix of every delivery's admission id, so a session log shows where the prompt came from.
const ADMISSION_PREFIX: &str = "review-v1-";

pub struct Delivery {
    outbox: Box<dyn outbox::Outbox>,
    /// Prompt URLs use this instance's base, as browser responses do (`ReviewState::present`):
    /// the instance that stored them may be a local port that has since closed, or another
    /// deployment.
    url_base: url::Url,
    /// The plan store, read to tell a plan comment's reader that its item changed since the
    /// comment was made. Only delivery tests run without one.
    plans: Option<Arc<dyn PlanSource>>,
    fence: fence::Fence,
}

/// What to tell the linked sessions about.
#[derive(Clone, Copy, Debug)]
pub(crate) enum News {
    /// Everything selected, in a review without a ledger.
    Selections,
    /// The submission with this number.
    Submission(u64),
}

/// Delivers `news` of `committed` in a background task. Only pushed and plan reviews are delivered;
/// local and worktree reviews have no linked sessions.
pub(crate) fn spawn(delivery: &Arc<Delivery>, committed: ReviewVersion, news: News) {
    if !matches!(
        committed.review.target,
        ReviewTarget::Commit { .. } | ReviewTarget::Plan { .. }
    ) {
        return;
    }
    let Some(reserved) = delivery.reserve(&committed) else {
        return;
    };
    let delivery = Arc::clone(delivery);
    tokio::spawn(async move { delivery.deliver_reserved(committed, news, reserved).await });
}

/// The fence key of a delivered review's target, which also names it in logs.
fn target_label(target: &ReviewTarget) -> Option<String> {
    match target {
        ReviewTarget::Commit { repo_id, head_sha } => Some(format!("repo {repo_id} @ {head_sha}")),
        ReviewTarget::Plan { plan_url } => Some(format!("plan {plan_url}")),
        _ => None,
    }
}

impl Delivery {
    pub fn new(
        registrations: Arc<Registrations>,
        client: async_nats::Client,
        replicas: usize,
        url_base: url::Url,
        plans: Arc<dyn PlanSource>,
    ) -> Self {
        let outbox = outbox::Sessions {
            registrations,
            sessions: SessionDelivery::new(client, replicas),
        };
        Self::with_outbox(Box::new(outbox), url_base, Some(plans))
    }

    fn with_outbox(
        outbox: Box<dyn outbox::Outbox>,
        url_base: url::Url,
        plans: Option<Arc<dyn PlanSource>>,
    ) -> Self {
        Self {
            outbox,
            url_base,
            plans,
            fence: fence::Fence::default(),
        }
    }

    /// Reserves the review's target in the fence before the task does anything else, so its
    /// record outlives pruning while the task prepares its prompt.
    fn reserve(&self, committed: &ReviewVersion) -> Option<fence::Reserved> {
        target_label(&committed.review.target).map(|label| self.fence.reserve(&label))
    }

    #[cfg(test)]
    async fn deliver(&self, committed: ReviewVersion, news: News) {
        if let Some(reserved) = self.reserve(&committed) {
            self.deliver_reserved(committed, news, reserved).await;
        }
    }

    async fn deliver_reserved(
        &self,
        committed: ReviewVersion,
        news: News,
        reserved: fence::Reserved,
    ) {
        if let News::Submission(number) = news {
            return self.deliver_submission(committed, number, reserved).await;
        }
        match committed.review.target.clone() {
            ReviewTarget::Commit { repo_id, head_sha } => {
                self.deliver_commit(committed, reserved, repo_id, &head_sha)
                    .await
            }
            ReviewTarget::Plan { plan_url } => {
                self.deliver_plan(committed, reserved, &plan_url).await
            }
            _ => {}
        }
    }

    async fn deliver_commit(
        &self,
        committed: ReviewVersion,
        reserved: fence::Reserved,
        repo_id: u64,
        head_sha: &str,
    ) {
        let Some(text) = self.text(&committed).await else {
            eprintln!(
                "harnx-review delivery failed: review of {} has no repository",
                reserved.key()
            );
            return;
        };
        let generation = &committed.review.generation;
        let revision = committed.revision;
        self.fenced_send(reserved, &committed, &text, |storage_key| {
            admission_id(repo_id, head_sha, generation, revision, storage_key)
        })
        .await;
    }

    async fn deliver_plan(
        &self,
        committed: ReviewVersion,
        reserved: fence::Reserved,
        plan_url: &str,
    ) {
        let Some(text) = self.text(&committed).await else {
            return;
        };
        let generation = &committed.review.generation;
        let revision = committed.revision;
        self.fenced_send(reserved, &committed, &text, |storage_key| {
            plan::plan_admission_id(plan_url, generation, revision, storage_key)
        })
        .await;
    }

    /// Sends what submission `number` sent, however many later ones already went out: each prompt
    /// has only its own. No later prompt repeats it, so what fails here is only in
    /// `reviews_feedback`, unless the reviewer sends the same submit again.
    ///
    /// A submission announced again keeps its admission id, so a session that already has the
    /// prompt doesn't get another. That id can also be stuck: when a session's turn ends between
    /// the admission of the prompt to it and the append, the append is refused, and so is every
    /// later one under the same id.
    async fn deliver_submission(
        &self,
        committed: ReviewVersion,
        number: u64,
        reserved: fence::Reserved,
    ) {
        let Some(target) = target_fields(&committed.review.target) else {
            return;
        };
        let label = format!("submission {number} to {}", reserved.key());
        let range = SubmissionRange::only(number);
        let plans = self.plans.as_deref();
        let Some(text) = submissions_text(&committed, &self.url_base, plans, range).await else {
            eprintln!("harnx-review delivery failed: {label} can't be described");
            return;
        };
        let _turn = reserved.turn().await;
        let rows = self.outbox.linked(&committed.review.target).await;
        let generation = &committed.review.generation;
        self.send(&label, rows, generation, &text, |storage_key| {
            submission_admission_id(&target, generation, number, storage_key)
        })
        .await;
    }

    async fn text(&self, committed: &ReviewVersion) -> Option<String> {
        feedback_text(committed, &self.url_base, self.plans.as_deref()).await
    }

    /// Sends `text` for `committed` unless a newer revision of the same review already went
    /// out, holding the review's turn so its deliveries go out one at a time. The revision is
    /// recorded only when the prompt reached a session, so a failed send doesn't hide an older
    /// one still on its way.
    async fn fenced_send(
        &self,
        reserved: fence::Reserved,
        committed: &ReviewVersion,
        text: &str,
        admission: impl Fn(&str) -> String,
    ) {
        let label = format!("review of {}", reserved.key());
        let Some(turn) = reserved.admit(committed.revision).await else {
            return;
        };
        let rows = self.outbox.linked(&committed.review.target).await;
        let generation = &committed.review.generation;
        if self.send(&label, rows, generation, text, admission).await {
            turn.delivered();
        }
    }

    /// Prompts every row of the review's current `generation` with `text`. True when the
    /// prompt reached at least one session's log. `label` says in logs what is sent.
    async fn send(
        &self,
        label: &str,
        rows: crate::error::Result<Vec<Registration>>,
        generation: &str,
        text: &str,
        admission: impl Fn(&str) -> String,
    ) -> bool {
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                eprintln!(
                    "harnx-review delivery failed: {label}: list linked sessions: {}",
                    error.message
                );
                return false;
            }
        };
        let mut sent = false;
        // Rows from an earlier generation belong to a review that expired and was reopened;
        // their sessions must link again before they hear about this one.
        for row in rows.into_iter().filter(|row| row.generation == generation) {
            let Some(row) = target(row) else {
                continue;
            };
            let id = admission(&row.storage_key);
            match self.outbox.deliver_text(&row, &id, text).await {
                Ok(DeliveryOutcome::Enqueued {
                    activation_error, ..
                }) => {
                    sent = true;
                    if let Some(error) = activation_error {
                        eprintln!(
                            "harnx-review delivery warning: {label} was appended to \
                             session {} ({}) but its worker was not woken: {error:#}",
                            row.session_id, row.storage_key
                        );
                    }
                }
                Ok(DeliveryOutcome::Missing) => eprintln!(
                    "harnx-review delivery warning: {label} skipped session {} ({}): it no longer \
                     exists",
                    row.session_id, row.storage_key
                ),
                Ok(DeliveryOutcome::Recreated) => eprintln!(
                    "harnx-review delivery warning: {label} skipped session {} ({}): it was deleted \
                     and recreated since it linked, and has to link again",
                    row.session_id, row.storage_key
                ),
                Err(error) => eprintln!(
                    "harnx-review delivery failed: {label} to session {} ({}): {error:#}",
                    row.session_id, row.storage_key
                ),
            }
        }
        sent
    }
}

/// All submitted feedback of `committed`, with URLs on `url_base`. Linked sessions get it for a
/// review without a ledger, and `wait` prints it for any. `None` for a
/// target that is never delivered or a commit review without a repository.
pub(crate) async fn feedback_text(
    committed: &ReviewVersion,
    url_base: &url::Url,
    plans: Option<&dyn PlanSource>,
) -> Option<String> {
    // Before the URLs change: the reader that checks this number has them as stored.
    let revision = feedback_revision(committed).ok()?;
    let committed = committed.clone().rebased(url_base);
    match &committed.review.target {
        ReviewTarget::Commit { repo_id, head_sha } => {
            prompt(&committed, revision, *repo_id, head_sha)
        }
        ReviewTarget::Plan { plan_url } => {
            let threads = agent_view(&committed.review).threads;
            let current = plan::current_revisions(plans, &threads).await;
            Some(plan::plan_prompt(&committed, revision, plan_url, &current))
        }
        _ => None,
    }
}

/// The delivery target a registration row names, or `None` for a session that polls for its
/// feedback and so must not be prompted.
fn target(row: Registration) -> Option<DeliveryTarget> {
    let route = match row.route {
        Route::Local { worker_id } => DeliveryRoute::Local { worker_id },
        Route::Cluster => DeliveryRoute::Cluster {
            cluster: row.cluster,
        },
        Route::Wait => return None,
    };
    Some(DeliveryTarget {
        storage_key: row.storage_key,
        session_id: row.session_id,
        agent: row.agent,
        session_created_at: row.session_created_at,
        route,
    })
}

/// One id per (review revision, session): a delivery repeated for the same committed revision
/// replays the existing log row instead of adding another.
pub(crate) fn admission_id(
    repo_id: u64,
    head_sha: &str,
    generation: &str,
    revision: u64,
    storage_key: &str,
) -> String {
    digest_id(&[
        &repo_id.to_string(),
        &head_sha.to_ascii_lowercase(),
        generation,
        &revision.to_string(),
        storage_key,
    ])
}

fn digest_id(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        // Length-prefixed so no two different tuples hash the same bytes.
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    let hex: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{ADMISSION_PREFIX}{hex}")
}

/// The prompt for `committed`: every submitted comment, or the header, URL and a note when that
/// would exceed 64 KiB. `None` for a document without a repository. `revision` is the one agents
/// may see, see [`feedback_revision`].
pub(crate) fn prompt(
    committed: &ReviewVersion,
    revision: u64,
    repo_id: u64,
    head_sha: &str,
) -> Option<String> {
    let review = submitted_projection(
        Some(committed.clone()),
        committed.review.repository.clone()?,
        head_sha,
        committed.review.url.clone(),
    );
    let mut full = full_prompt(&review, repo_id);
    let notice = retrieval_notice(&retrieval_args(&committed.review, revision));
    full.push_str(&format!("\nrevision: {revision}\n{notice}"));
    if full.len() <= MACHINE_BYTES {
        return Some(full);
    }
    Some(format!(
        "Review submitted for repo_id {repo_id}, head_sha {head_sha}\ngeneration: {}\nrevision: {revision}\n\nThe submitted feedback is larger than 64 KiB. {notice}",
        committed.review.generation
    ))
}

fn header(review: &SubmittedReview) -> String {
    format!(
        "Review submitted for {}/{} @ {}\n{}",
        review.repo.name.owner, review.repo.name.name, review.head_sha, review.url
    )
}

fn full_prompt(review: &SubmittedReview, repo_id: u64) -> String {
    let generation = review.generation.as_deref().unwrap_or_default();
    let mut text = header(review);
    let _ = write!(
        text,
        "\n\nrepo_id: {repo_id}\nhead_sha: {}\ngeneration: {generation}\n",
        review.head_sha
    );
    let approvers: Vec<String> = review
        .reviewers
        .iter()
        .filter(|ready| ready.selected.is_empty())
        .map(|ready| author(&ready.author))
        .collect();
    if review.comments.is_empty() {
        text.push_str("\nReview submitted with no comments (approved)");
        if !approvers.is_empty() {
            let _ = write!(text, " by {}", approvers.join(", "));
        }
        text.push_str(".\n");
        return text;
    }
    if !approvers.is_empty() {
        let _ = writeln!(
            text,
            "\nApproved with no comments by {}.",
            approvers.join(", ")
        );
    }
    let _ = writeln!(text, "\n{} submitted comment(s):", review.comments.len());
    for comment in &review.comments {
        push_comment(&mut text, comment);
    }
    text.push_str(&commit_instructions(repo_id, &review.head_sha, generation));
    text
}

fn push_comment(text: &mut String, comment: &AgentThread) {
    push_place(text, comment);
    let _ = writeln!(text, "body:\n{}", body_text(comment));
}

/// Everything about a comment that comes before its text: how to name it and what it's on.
fn push_place(text: &mut String, comment: &AgentThread) {
    let anchor = &comment.anchor;
    let git = anchor.git();
    let path = match &anchor.location {
        AnchorLocation::Git(git) => git
            .file
            .new_path
            .as_deref()
            .or(git.file.old_path.as_deref())
            .unwrap_or("(unknown file)"),
        AnchorLocation::Plan { plan } => &plan.item_url,
    };
    let quote = git.and_then(|git| git.quote.as_ref());
    let _ = write!(
        text,
        "\n---\ncomment_id: {}\nversion: {}\nauthor: {}\nfile: {path}",
        comment.id,
        comment.version,
        author(&comment.author)
    );
    if let Some(quote) = quote {
        let side = match quote.side {
            crate::model::Side::Old => "old",
            crate::model::Side::New => "new",
        };
        let _ = write!(text, " ({side} lines {}-{})", quote.start, quote.end);
    }
    let _ = writeln!(text, "\nanchor: {}", anchor.url);
    if let Some(quote) = quote {
        text.push_str("quote:\n");
        for line in quote.text.lines() {
            let _ = writeln!(text, "> {line}");
        }
    }
}

/// Stands in for a comment that's still a draft in a thread where someone submitted a reply.
pub(crate) const DRAFT_BODY: &str =
    "(not submitted yet by its author; reviews_feedback returns the submitted replies)";

fn body_text(comment: &AgentThread) -> &str {
    comment.body.as_deref().unwrap_or(DRAFT_BODY)
}

fn author(author: &ReviewAuthor) -> String {
    match author {
        ReviewAuthor::Github { login, .. } => format!("@{login}"),
        ReviewAuthor::Machine { principal } => principal.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_ids_are_stable_distinct_and_unreserved() {
        let key = "a".repeat(64);
        let id = admission_id(7, "ABC", "g1", 3, &key);
        assert_eq!(id, admission_id(7, "abc", "g1", 3, &key));
        assert!(id.starts_with(ADMISSION_PREFIX));
        assert!(!harnx_core::runtime_note::is_reserved_message_id(&id));
        for other in [
            admission_id(8, "abc", "g1", 3, &key),
            admission_id(7, "abd", "g1", 3, &key),
            admission_id(7, "abc", "g2", 3, &key),
            admission_id(7, "abc", "g1", 4, &key),
            admission_id(7, "abc", "g1", 3, &"b".repeat(64)),
        ] {
            assert_ne!(id, other);
        }
    }

    fn version(comments: usize, body: &str, select: bool) -> ReviewVersion {
        let mut doc = crate::reviews::model::test_support::doc();
        let sha = "a".repeat(40);
        let mut selected = Vec::new();
        for n in 0..comments {
            let id = format!("c{n}");
            doc.comments.push(
                serde_json::from_value(serde_json::json!({
                    "id": id,
                    "author": {"kind": "github", "github_user_id": 5, "login": "alice"},
                    "content_version": 1,
                    "version": 2,
                    "body": body,
                    "anchor": {
                        "snapshot": {
                            "repo": doc.repository,
                            "source": "github",
                            "base_sha": sha,
                            "head_sha": sha,
                            "merge_base_sha": sha,
                            "worktree": null,
                        },
                        "file": {"status": "modified", "new_path": "src/lib.rs", "binary": false, "large": false},
                        "quote": {"side": "new", "start": 3, "end": 4, "text": "let a = 1;\nlet b = 2;", "blob_id": "b"},
                        "url": "http://localhost/review#c",
                    },
                    "replies": [],
                    "completed": false,
                    "created_at": "2026-12-11T00:00:00Z",
                    "updated_at": "2026-12-11T00:00:00Z",
                }))
                .unwrap(),
            );
            if select {
                selected.push(serde_json::json!({"id": id, "content_version": 1}));
            }
        }
        doc.reviewers.as_mut().unwrap().insert(
            5,
            serde_json::from_value(serde_json::json!({
                "author": {"kind": "github", "github_user_id": 5, "login": "alice"},
                "selected": selected,
            }))
            .unwrap(),
        );
        ReviewVersion {
            revision: 9,
            review: doc,
        }
    }

    #[test]
    fn prompt_lists_each_submitted_comment() {
        let text = prompt(&version(2, "please fix", true), 9, 42, &"a".repeat(40)).unwrap();
        assert!(text.starts_with(&format!(
            "Review submitted for o/r @ {}\nhttp://localhost/review\n",
            "a".repeat(40)
        )));
        for expected in [
            "repo_id: 42",
            "generation: g",
            "2 submitted comment(s)",
            "comment_id: c0",
            "comment_id: c1",
            "version: 2",
            "author: @alice",
            "file: src/lib.rs (new lines 3-4)",
            "> let a = 1;\n> let b = 2;",
            "body:\nplease fix",
            "reviews_reply",
            "reviews_resolve",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text}");
        }
    }

    #[test]
    fn empty_selection_is_an_approval() {
        let text = prompt(&version(1, "draft", false), 9, 42, &"a".repeat(40)).unwrap();
        assert!(
            text.contains("Review submitted with no comments (approved) by @alice."),
            "{text}"
        );
        assert!(
            !text.contains("draft"),
            "unsubmitted comments stay private: {text}"
        );
    }

    #[test]
    fn oversized_feedback_names_pinned_retrieval_arguments() {
        let body = "x".repeat(16 * 1024);
        let text = prompt(&version(5, &body, true), 9, 42, &"a".repeat(40)).unwrap();
        assert!(text.len() < 1024, "{}", text.len());
        assert!(text.contains("reviews_feedback"));
        assert!(text.contains("\"revision\":9"));
        assert!(text.contains("\"repo_id\":42"));
        assert!(text.contains("\"byte_offset\":0"));
        assert!(!text.contains("Open the review URL"));
        assert!(text.contains("larger than 64 KiB"));
    }
}
