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
pub(super) mod test_support {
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
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutViewed {
    pub generation: String,
    pub expected_revision: u64,
    pub file: ViewedFile,
}
