// SPDX-License-Identifier: MIT OR Apache-2.0

//! Submit delivery: when a reviewer's submit changes their ready selection on a pushed review,
//! every session linked to that review gets the submitted feedback as a user prompt.
//!
//! Each session is prompted the way any external harnx client prompts one: the text is appended
//! to the session's log under an admission id, then the session's worker is woken on its
//! activation subject. A session whose worker is gone keeps the prompt in its log until a worker
//! next picks the session up, as with any prompt. Delivery is best effort: failures are logged,
//! never retried, and never fail the submit.

use crate::{
    model::ReviewTarget,
    reviews::{
        model::{ReviewAuthor, ReviewComment, ReviewVersion, SubmittedReview},
        projection::{submitted_projection, MACHINE_BYTES},
        registrations::{Registration, Registrations, Route},
    },
};
use anyhow::Context;
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_session::DurableTextEnqueue,
    nats_session_metadata::{self, SessionMetadata, SessionMetadataStore},
    NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer,
};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, sync::Arc};

/// Prefix of every delivery's admission id, so a session log shows where the prompt came from.
const ADMISSION_PREFIX: &str = "review-v1-";

pub struct Delivery {
    registrations: Arc<Registrations>,
    sessions: Sessions,
    /// Prompt URLs use this instance's base, as browser responses do (`ReviewState::present`):
    /// the instance that stored them may be a local port that has since closed, or another
    /// deployment.
    url_base: url::Url,
}

/// Appends prompts to existing harnx sessions.
struct Sessions {
    client: async_nats::Client,
    js: async_nats::jetstream::Context,
    replicas: usize,
}

/// Delivers `committed` in a background task. Only pushed reviews are delivered; local and
/// worktree reviews have no linked sessions.
pub fn spawn(delivery: &Arc<Delivery>, committed: ReviewVersion) {
    if !matches!(committed.review.target, ReviewTarget::Commit { .. }) {
        return;
    }
    let delivery = Arc::clone(delivery);
    tokio::spawn(async move { delivery.deliver(committed).await });
}

impl Delivery {
    pub fn new(
        registrations: Arc<Registrations>,
        client: async_nats::Client,
        replicas: usize,
        url_base: url::Url,
    ) -> Self {
        Self {
            registrations,
            sessions: Sessions {
                js: async_nats::jetstream::new(client.clone()),
                client,
                replicas,
            },
            url_base,
        }
    }

    async fn deliver(&self, committed: ReviewVersion) {
        let ReviewTarget::Commit { repo_id, head_sha } = committed.review.target.clone() else {
            return;
        };
        let committed = committed.rebased(&self.url_base);
        let generation = committed.review.generation.clone();
        let revision = committed.revision;
        let text = prompt(&committed, repo_id, &head_sha);
        let rows = match self.registrations.list(repo_id, &head_sha).await {
            Ok(rows) => rows,
            Err(error) => {
                eprintln!(
                    "harnx-review delivery failed: list sessions linked to repo {repo_id} @ {head_sha}: {}",
                    error.message
                );
                return;
            }
        };
        // Rows from an earlier generation belong to a review that expired and was reopened;
        // their sessions must link again before they hear about this one.
        for row in rows.iter().filter(|row| row.generation == generation) {
            let id = admission_id(repo_id, &head_sha, &generation, revision, &row.storage_key);
            match self.sessions.prompt(row, &id, &text).await {
                Ok(Prompted::Enqueued(enqueued)) => {
                    if let Some(error) = enqueued.activation_error() {
                        eprintln!(
                            "harnx-review delivery warning: review of repo {repo_id} @ {head_sha} was \
                             appended to session {} ({}) but its worker was not woken: {error:#}",
                            row.session_id, row.storage_key
                        );
                    }
                }
                Ok(Prompted::Missing) => eprintln!(
                    "harnx-review delivery warning: session {} ({}) linked to repo {repo_id} @ \
                     {head_sha} no longer exists; skipped",
                    row.session_id, row.storage_key
                ),
                Ok(Prompted::Recreated) => eprintln!(
                    "harnx-review delivery warning: session {} ({}) linked to repo {repo_id} @ \
                     {head_sha} was deleted and recreated since it linked; skipped until it links \
                     again",
                    row.session_id, row.storage_key
                ),
                Err(error) => eprintln!(
                    "harnx-review delivery failed: review of repo {repo_id} @ {head_sha} to \
                     session {} ({}): {error:#}",
                    row.session_id, row.storage_key
                ),
            }
        }
    }
}

/// What became of one linked session's prompt.
enum Prompted {
    Enqueued(DurableTextEnqueue),
    /// The session record was gone at lookup.
    Missing,
    /// The session id now names a different incarnation than the one that linked.
    Recreated,
}

/// Replicas of `cluster`'s session buckets: the local cluster is always single-replica,
/// whatever this process's NATS uses.
fn session_replicas(cluster: &str, replicas: usize) -> usize {
    if cluster == LOCAL_CLUSTER_KEY {
        1
    } else {
        replicas
    }
}

/// The metadata record of the session stored under `storage_key`, if it exists. Opens the
/// metadata bucket without creating it: an absent bucket means no session has a record yet.
pub(crate) async fn session_metadata(
    js: &async_nats::jetstream::Context,
    storage_key: &str,
) -> anyhow::Result<Option<SessionMetadata>> {
    let store = match js
        .get_key_value(nats_session_metadata::SESSION_METADATA_BUCKET)
        .await
    {
        Ok(store) => SessionMetadataStore::from_store(store, js.client()),
        Err(error) if harnx_runtime::nats_admin::kv_bucket_missing(&error) => return Ok(None),
        Err(error) => return Err(error).context("open session metadata"),
    };
    Ok(store
        .get(storage_key)
        .await
        .context("read session metadata")?
        .map(|record| record.metadata))
}

impl Sessions {
    /// Appends `text` to the linked session and wakes its worker, if the session that linked
    /// still exists. A session already missing at this lookup is skipped, not created. One
    /// deleted between the lookup and the append can be recreated by the append, the same as
    /// when a frontend reopens a session someone just deleted; that race is accepted.
    async fn prompt(&self, row: &Registration, id: &str, text: &str) -> anyhow::Result<Prompted> {
        let replicas = session_replicas(&row.cluster, self.replicas);
        let Some(metadata) = session_metadata(&self.js, &row.storage_key).await? else {
            return Ok(Prompted::Missing);
        };
        if metadata.created_at != row.session_created_at {
            return Ok(Prompted::Recreated);
        }
        // Rebuilt the way frontends reopen an existing session; nothing here is written, since
        // the record already exists.
        let mut initializer =
            SessionInitializer::for_agent(metadata.agent.clone(), metadata.variables.clone());
        initializer.overrides = metadata.overrides.clone();
        initializer.tool_context = nats_session_metadata::tool_context(&metadata)?;
        initializer.parent = metadata.parent.clone();
        let activation_route = match &row.route {
            Route::Local { worker_id } => SessionActivationRoute::WorkerTargeted {
                session_scope: LOCAL_CLUSTER_KEY.to_owned(),
                worker_id: worker_id.clone(),
            },
            Route::Cluster => SessionActivationRoute::ClusterShared,
        };
        let session = NatsSession::new_with_resolved_replicas(
            NatsSessionConfig {
                cluster: row.cluster.clone(),
                initializer,
                session_id: Some(metadata.session_id.clone()),
                activation_route,
            },
            replicas,
            self.client.clone(),
            self.js.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await
        .context("open session")?
        .with_external_admission()
        .with_admission_id(id.to_owned())
        .with_steering_admission();
        Ok(Prompted::Enqueued(session.enqueue_text(text).await?))
    }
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
    let mut digest = Sha256::new();
    for part in [
        repo_id.to_string().as_str(),
        &head_sha.to_ascii_lowercase(),
        generation,
        &revision.to_string(),
        storage_key,
    ] {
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

/// The prompt for `committed`: every submitted comment at that revision, or the header, URL and
/// a note when that would exceed 64 KiB.
pub(crate) fn prompt(committed: &ReviewVersion, repo_id: u64, head_sha: &str) -> String {
    let review = submitted_projection(
        Some(committed.clone()),
        committed.review.repository.clone(),
        head_sha,
        committed.review.url.clone(),
    );
    let full = full_prompt(&review, repo_id);
    if full.len() <= MACHINE_BYTES {
        return full;
    }
    format!(
        "{}\n\nThe submitted feedback is larger than 64 KiB, too large to include here. Open the \
         review URL to read it.\n",
        header(&review)
    )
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
    let _ = write!(
        text,
        "\nAnswer a comment with reviews_reply, or mark it done with reviews_resolve, passing \
         repo_id {repo_id}, head_sha {}, generation {generation}, and the comment's comment_id \
         and version.\n",
        review.head_sha
    );
    text
}

fn push_comment(text: &mut String, comment: &ReviewComment) {
    let anchor = &comment.anchor;
    let path = anchor
        .file
        .new_path
        .as_deref()
        .or(anchor.file.old_path.as_deref())
        .unwrap_or("(unknown file)");
    let _ = write!(
        text,
        "\n---\ncomment_id: {}\nversion: {}\nauthor: {}\nfile: {path}",
        comment.id,
        comment.version,
        author(&comment.author)
    );
    if let Some(quote) = &anchor.quote {
        let side = match quote.side {
            crate::model::Side::Old => "old",
            crate::model::Side::New => "new",
        };
        let _ = write!(text, " ({side} lines {}-{})", quote.start, quote.end);
    }
    let _ = writeln!(text, "\nanchor: {}", anchor.url);
    if let Some(quote) = &anchor.quote {
        text.push_str("quote:\n");
        for line in quote.text.lines() {
            let _ = writeln!(text, "> {line}");
        }
    }
    let _ = writeln!(text, "body:\n{}", comment.body);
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
        doc.reviewers.insert(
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
        let text = prompt(&version(2, "please fix", true), 42, &"a".repeat(40));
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
        let text = prompt(&version(1, "draft", false), 42, &"a".repeat(40));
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
    fn oversized_feedback_falls_back_to_the_url() {
        let body = "x".repeat(16 * 1024);
        let text = prompt(&version(5, &body, true), 42, &"a".repeat(40));
        assert!(text.len() < 1024, "{}", text.len());
        assert!(text.contains("http://localhost/review"));
        assert!(text.contains("larger than 64 KiB"));
    }
}
