// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::model::{FileEntry, FileRequest, Quote, Repository, ReviewTarget, Side, Snapshot};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewAuthor {
    Github { github_user_id: u64, login: String },
    Machine { principal: String },
}
impl From<&crate::auth::BrowserActor> for ReviewAuthor {
    fn from(actor: &crate::auth::BrowserActor) -> Self {
        Self::Github {
            github_user_id: actor.github_user_id,
            login: actor.login.clone(),
        }
    }
}
impl ReviewAuthor {
    pub fn owns(&self, user: u64) -> bool {
        matches!(self, Self::Github { github_user_id, .. } if *github_user_id == user)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommentAnchor {
    pub snapshot: Snapshot,
    pub file: FileEntry,
    pub quote: Option<Quote>,
    pub url: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewReply {
    pub id: String,
    pub author: ReviewAuthor,
    pub body: String,
    pub created_at: DateTime<Utc>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: String,
    pub author: ReviewAuthor,
    /// Only text edits increment content_version; replies/completion increment version instead.
    pub content_version: u64,
    pub version: u64,
    pub body: String,
    pub anchor: CommentAnchor,
    pub replies: Vec<ReviewReply>,
    pub completed: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedComment {
    pub id: String,
    pub content_version: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewerReady {
    pub author: ReviewAuthor,
    pub selected: Vec<SelectedComment>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewDoc {
    pub repository: Repository,
    pub target: ReviewTarget,
    pub generation: String,
    pub url: String,
    pub comments: Vec<ReviewComment>,
    pub reviewers: BTreeMap<u64, ReviewerReady>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Recent `Idempotency-Key` writes, oldest first. Stored only: API responses omit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub idempotency: Vec<IdempotencyRecord>,
}
/// One deduplicated create/reply. `key` digests actor, operation (and thread) and client key;
/// `request` digests the request content so a reused key with other content is rejected.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    pub key: String,
    pub request: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewVersion {
    pub revision: u64,
    #[serde(serialize_with = "public_review")]
    pub review: ReviewDoc,
}
impl ReviewVersion {
    /// Moves the review and anchor URLs onto `base`, keeping the route path, query and fragment.
    /// Instances share one store but each serves on its own origin (a local port or a hosted
    /// base with its own path prefix).
    pub fn rebased(mut self, base: &url::Url) -> Self {
        rebase_url(&mut self.review.url, base);
        for comment in &mut self.review.comments {
            rebase_url(&mut comment.anchor.url, base);
        }
        self
    }
}
fn rebase_url(value: &mut String, base: &url::Url) {
    let Ok(stored) = url::Url::parse(value) else {
        return;
    };
    let mut url = base.clone();
    match compare_route(stored.path()) {
        Some(route) => url.set_path(&format!("{}{route}", base.path())),
        None => url.set_path(stored.path()),
    }
    url.set_query(stored.query());
    url.set_fragment(stored.fragment());
    *value = url.into();
}
/// The `<owner>/<repo>/compare/<range>` tail of a review URL path, without the base path
/// prefix of the deployment that stored it. `None` for paths without that shape.
fn compare_route(path: &str) -> Option<&str> {
    let segments: Vec<&str> = path.split('/').collect();
    // The last `compare` before the range: owner or repo may also be named `compare`.
    let compare = segments[..segments.len().saturating_sub(1)]
        .iter()
        .rposition(|segment| *segment == "compare")?;
    let owner = compare.checked_sub(2)?;
    let skipped: usize = segments[..owner].iter().map(|s| s.len() + 1).sum();
    let route = &path[skipped..];
    (!segments[owner].is_empty() && !segments[owner + 1].is_empty()).then_some(route)
}
/// The response view of a stored document: everything except idempotency records.
fn public_review<S: serde::Serializer>(doc: &ReviewDoc, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Public<'a> {
        repository: &'a Repository,
        target: &'a ReviewTarget,
        generation: &'a str,
        url: &'a str,
        comments: &'a [ReviewComment],
        reviewers: &'a BTreeMap<u64, ReviewerReady>,
        created_at: &'a DateTime<Utc>,
        updated_at: &'a DateTime<Utc>,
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
        idempotency: _,
    } = doc;
    Public {
        repository,
        target,
        generation,
        url,
        comments,
        reviewers,
        created_at,
        updated_at,
    }
    .serialize(serializer)
}
#[cfg(test)]
pub(crate) mod test_support {
    use super::ReviewDoc;

    /// An empty review document.
    pub fn doc() -> ReviewDoc {
        serde_json::from_value(serde_json::json!({
            "repository": {"id": 42, "name": {"owner": "o", "name": "r"}, "default_branch": "main"},
            "target": {"kind": "commit", "repo_id": 42, "head_sha": "a".repeat(40)},
            "generation": "g",
            "url": "http://localhost/review",
            "comments": [],
            "reviewers": {},
            "created_at": "2026-12-11T00:00:00Z",
            "updated_at": "2026-12-11T00:00:00Z",
        }))
        .unwrap()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn rebased(stored: &str, base: &str) -> String {
        let mut value = stored.to_owned();
        rebase_url(&mut value, &base.parse().unwrap());
        value
    }

    #[test]
    fn rebasing_replaces_the_stored_base_prefix_with_the_new_one() {
        let range = "o/r/compare/a...b?repo_id=1#c-1";
        let hosted = format!("https://review.example/review/{range}");
        let local = format!("http://127.0.0.1:4000/{range}");
        assert_eq!(
            rebased(&hosted, "http://127.0.0.1:5000/"),
            format!("http://127.0.0.1:5000/{range}")
        );
        assert_eq!(rebased(&local, "https://review.example/review/"), hosted);
        assert_eq!(rebased(&hosted, "https://review.example/review/"), hosted);
        // Owners and repositories named `compare` keep their segments.
        assert_eq!(
            rebased("https://h/p/compare/compare/compare/abc", "http://l/"),
            "http://l/compare/compare/compare/abc"
        );
        // Paths that aren't review routes keep their path.
        assert_eq!(
            rebased("https://h/p/other", "http://l/x/"),
            "http://l/p/other"
        );
        assert_eq!(
            rebased("https://h/compare/abc", "http://l/x/"),
            "http://l/compare/abc"
        );
        // An empty owner segment or a missing range isn't a review route.
        assert_eq!(
            rebased("https://h/p//r/compare/abc", "http://l/x/"),
            "http://l/p//r/compare/abc"
        );
        assert_eq!(
            rebased("https://h/p/o/r/compare", "http://l/x/"),
            "http://l/p/o/r/compare"
        );
        // One prefixed deployment to another swaps the prefix.
        assert_eq!(
            rebased("https://h/a/b/o/r/compare/abc?x=1", "https://n/c/"),
            "https://n/c/o/r/compare/abc?x=1"
        );
    }

    #[test]
    fn public_review_omits_idempotency_records() {
        let mut doc = test_support::doc();
        doc.idempotency.push(IdempotencyRecord {
            key: "k".into(),
            request: "r".into(),
        });
        let public = public_review(&doc, serde_json::value::Serializer).unwrap();
        let stored = serde_json::to_value(&doc).unwrap();
        assert!(stored.get("idempotency").is_some());
        let mut expected = stored;
        expected.as_object_mut().unwrap().remove("idempotency");
        assert_eq!(public, expected);
        let version = serde_json::to_value(ReviewVersion {
            revision: 1,
            review: doc,
        })
        .unwrap();
        assert_eq!(version["review"], public);
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmittedReview {
    pub repo: Repository,
    pub head_sha: String,
    pub review_exists: bool,
    pub ready: bool,
    pub reviewers: Vec<ReviewerReady>,
    pub comments: Vec<ReviewComment>,
    pub url: String,
    pub generation: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LineSelection {
    pub side: Side,
    pub start: u32,
    pub end: u32,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateComment {
    pub generation: String,
    pub body: String,
    pub locator: FileRequest,
    pub lines: Option<LineSelection>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditComment {
    pub generation: String,
    pub content_version: u64,
    pub body: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteComment {
    pub generation: String,
    pub content_version: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitReview {
    pub generation: String,
    pub expected_revision: u64,
    pub selected: Vec<SelectedComment>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddReply {
    pub generation: String,
    pub version: u64,
    pub body: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetCompleted {
    pub generation: String,
    pub version: u64,
    pub completed: bool,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewedFile {
    pub base_sha: String,
    pub merge_base_sha: String,
    pub path: String,
    pub old_id: Option<String>,
    pub new_id: Option<String>,
    pub viewed: bool,
    pub collapsed: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ViewedState {
    pub generation: String,
    pub github_user_id: u64,
    pub files: BTreeMap<String, ViewedFile>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ViewedVersion {
    pub revision: u64,
    pub viewed: ViewedState,
}
/// `GET .../viewed` response: the viewed version plus the review version from the same
/// generation-fenced read, so a client can refresh both with one request.
#[derive(Clone, Debug, Serialize)]
pub struct ViewedWithReview {
    #[serde(flatten)]
    pub viewed: ViewedVersion,
    pub review: ReviewVersion,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutViewed {
    pub generation: String,
    pub expected_revision: u64,
    pub file: ViewedFile,
}
