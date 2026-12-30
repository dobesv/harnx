// SPDX-License-Identifier: MIT OR Apache-2.0

use super::ledger::{CompletedBy, ReviewLedger, SentText};
use super::public_view::public_review;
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
    /// The human reviewer's stable identity; logins can change. `None` for agents.
    pub(crate) fn reviewer_id(&self) -> Option<u64> {
        match self {
            Self::Github { github_user_id, .. } => Some(*github_user_id),
            Self::Machine { .. } => None,
        }
    }
}
/// Where a comment points, plus the browser URL that shows it.
///
/// Stored git anchors keep their original flat shape (`snapshot`, `file`, `quote`, `url`); plan
/// anchors are `{ "plan": {...}, "url": ... }`. Both live in the same `comments` array, so the
/// location is flattened and told apart by which fields are present.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommentAnchor {
    #[serde(flatten)]
    pub location: AnchorLocation,
    pub url: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AnchorLocation {
    /// A file in a git comparison. Every record stored before plan review has this form.
    Git(Box<GitAnchor>),
    /// A plan item or a plan attachment.
    Plan { plan: PlanAnchor },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitAnchor {
    pub snapshot: Snapshot,
    pub file: FileEntry,
    pub quote: Option<Quote>,
}
impl CommentAnchor {
    pub fn git(&self) -> Option<&GitAnchor> {
        match &self.location {
            AnchorLocation::Git(git) => Some(git.as_ref()),
            AnchorLocation::Plan { .. } => None,
        }
    }
    pub fn plan(&self) -> Option<&PlanAnchor> {
        match &self.location {
            AnchorLocation::Git(_) => None,
            AnchorLocation::Plan { plan } => Some(plan),
        }
    }
}
/// A comment on a plan item (`cid:plan:` index, task or note URL) or on an attachment
/// (`cid:media:` URL) referenced from the plan.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanAnchor {
    pub item_url: String,
    /// KV revision of the item the comment was made against. Absent for attachments, which are
    /// content addressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// 1-based inclusive line range over the item's stored content. Absent for a comment on the
    /// whole item or attachment; attachments never carry lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<PlanLines>,
    /// The quoted lines at `revision`, derived by the server. Kept when the item changes later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<PlanQuote>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanLines {
    pub start: u32,
    pub end: u32,
}
/// Plan item lines as they read when the comment was made. Unlike [`Quote`] there is no git side
/// or blob id: the item URL and revision in the anchor identify the content.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanQuote {
    pub start: u32,
    pub end: u32,
    pub text: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewReply {
    pub id: String,
    pub author: ReviewAuthor,
    pub body: String,
    pub created_at: DateTime<Utc>,
    /// Submission that sent this human reply. Agent replies never have one: they're always
    /// visible. Only set in reviews with a ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<u64>,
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
    /// What agents see. A human reopening not sent yet is in `reopened_by`.
    pub completed: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    // The rest is only set in reviews with a ledger.
    /// When and in which wording this comment was sent. `None`: agents must not see its text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<SentText>,
    /// Who reopened the thread, until that person submits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopened_by: Option<ReviewAuthor>,
    /// The submission that last sent a reopening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopened_in: Option<u64>,
    /// Who completed the thread. `None` on a completed thread: unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_by: Option<CompletedBy>,
    /// The version agents are given and checked against, once unsent changes made it differ
    /// from `version`. `None`: the same as `version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<u64>,
    /// Logins of the reviewers who still had unsent text here at the last submit in the
    /// thread. Agents get this instead of who has some now: it changes only when they can see
    /// another change too, so it can't tell them that someone is typing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsubmitted_by: Vec<String>,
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
    /// The reviewed repository. `None` for plan reviews, which have no repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<Repository>,
    pub target: ReviewTarget,
    pub generation: String,
    pub url: String,
    pub comments: Vec<ReviewComment>,
    /// Each reviewer's ready selection, in reviews without a ledger. Exactly one of this and
    /// `ledger` is present; `ReviewStore::decode_doc` refuses other records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<BTreeMap<u64, ReviewerReady>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// How many submits this generation has had. A repeat of a reviewer's current submit isn't
    /// counted. Stored only: API responses omit it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub submits: u64,
    /// Recent `Idempotency-Key` writes, oldest first. Stored only: API responses omit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub idempotency: Vec<IdempotencyRecord>,
    /// Plan reviews only: the capability token in the link `reviews_link_plan` returns. One per
    /// generation. Stored only: API responses, review URLs and delivery messages omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<PlanToken>,
    /// What was submitted, in reviews that use the submission rules. Versions that don't know
    /// this field miss the required `reviewers` and refuse the record, instead of dropping the
    /// send history on their next write or showing unsent text to agents. Browsers get
    /// its submissions and standing verdicts through `public_view`, without the idempotency digests
    /// and the deleted threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<ReviewLedger>,
}
/// A plan review's capability token. `Debug` hides the value so the token can't reach logs
/// through a derived `Debug` of the document.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlanToken(String);
impl PlanToken {
    pub fn new(value: String) -> Self {
        Self(value)
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for PlanToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlanToken(<redacted>)")
    }
}
/// One deduplicated create/reply. `key` digests actor, operation (and thread) and client key;
/// `request` digests the request content so a reused key with other content is rejected.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    pub key: String,
    pub request: String,
    /// Id of the comment or reply the write created, so a replay can name it. Absent in
    /// records written before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewVersion {
    pub revision: u64,
    #[serde(serialize_with = "public_review")]
    pub review: ReviewDoc,
}
impl ReviewVersion {
    /// Moves the review and anchor URLs onto `base`, keeping the route path (a compare range or
    /// `plans/<plan>`), query and fragment.
    /// Instances share one store but each serves on its own origin (a local port or a hosted
    /// base with its own path prefix).
    ///
    /// The review's target picks the route parser, since a base path can itself look like
    /// either route (`https://h/a/b/compare/` makes plan URLs read as compare ranges). Plan
    /// reviews only hold plan anchors and git reviews only git anchors.
    pub fn rebased(mut self, base: &url::Url) -> Self {
        let route = match self.review.target {
            ReviewTarget::Plan { .. } => Route::Plan,
            _ => Route::Compare,
        };
        rebase_url(&mut self.review.url, base, route);
        for comment in &mut self.review.comments {
            rebase_url(&mut comment.anchor.url, base, route);
        }
        self
    }
}
/// Which route tail of a stored URL path is kept across bases.
#[derive(Clone, Copy)]
enum Route {
    Compare,
    Plan,
}
impl Route {
    fn tail(self, path: &str) -> Option<&str> {
        match self {
            Self::Compare => compare_route(path),
            Self::Plan => plan_route(path),
        }
    }
}
fn rebase_url(value: &mut String, base: &url::Url, route: Route) {
    let Ok(stored) = url::Url::parse(value) else {
        return;
    };
    let mut url = base.clone();
    match route.tail(stored.path()) {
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
/// The `plans/<plan>` tail of a plan review URL path, without the base path prefix of the
/// deployment that stored it. The plan segment is `encodeURIComponent`-encoded, so it never
/// holds a `/`.
fn plan_route(path: &str) -> Option<&str> {
    let (rest, plan) = path.rsplit_once('/')?;
    let prefix = rest.strip_suffix("plans")?;
    (!plan.is_empty() && (prefix.is_empty() || prefix.ends_with('/')))
        .then(|| &path[prefix.len()..])
}
fn is_zero(count: &u64) -> bool {
    *count == 0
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

    fn rebased_with(stored: &str, base: &str, route: Route) -> String {
        let mut value = stored.to_owned();
        rebase_url(&mut value, &base.parse().unwrap(), route);
        value
    }
    fn rebased(stored: &str, base: &str) -> String {
        rebased_with(stored, base, Route::Compare)
    }
    fn rebased_plan(stored: &str, base: &str) -> String {
        rebased_with(stored, base, Route::Plan)
    }

    #[test]
    fn rebasing_moves_plan_review_urls_across_base_prefixes() {
        let route = "plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fp#item";
        let hosted = format!("https://review.example/review/{route}");
        let local = format!("http://127.0.0.1:4000/{route}");
        assert_eq!(
            rebased_plan(&hosted, "http://127.0.0.1:5000/"),
            format!("http://127.0.0.1:5000/{route}")
        );
        assert_eq!(
            rebased_plan(&local, "https://review.example/review/"),
            hosted
        );
        // `xplans/...` and a bare `plans/` aren't plan routes.
        assert_eq!(
            rebased_plan("https://h/p/xplans/abc", "http://l/x/"),
            "http://l/p/xplans/abc"
        );
        assert_eq!(
            rebased_plan("https://h/p/plans/", "http://l/x/"),
            "http://l/p/plans/"
        );
    }

    /// A base path ending in `<a>/<b>/compare/` makes plan URLs look like compare ranges, so
    /// the review's target, not the URL's shape, picks the parser.
    #[test]
    fn rebasing_picks_the_route_from_the_review_target() {
        let plan_url = "cid:plan:pantheon/daedalus/ayLHiQ/p";
        let enc = "cid%3Aplan%3Apantheon%2Fdaedalus%2FayLHiQ%2Fp";
        let mut doc = test_support::doc();
        doc.repository = None;
        doc.target = ReviewTarget::Plan {
            plan_url: plan_url.to_owned(),
        };
        doc.url = format!("https://h/a/b/compare/plans/{enc}");
        let version = ReviewVersion {
            revision: 1,
            review: doc,
        }
        .rebased(&"http://l/".parse().unwrap());
        assert_eq!(version.review.url, format!("http://l/plans/{enc}"));

        let mut doc = test_support::doc();
        doc.url = "https://h/a/b/compare/o/r/compare/x...y".to_owned();
        let version = ReviewVersion {
            revision: 1,
            review: doc,
        }
        .rebased(&"http://l/".parse().unwrap());
        assert_eq!(version.review.url, "http://l/o/r/compare/x...y");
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
    fn public_review_omits_what_is_only_stored() {
        let mut doc = test_support::doc();
        doc.access_token = Some(PlanToken::new("secret-token".into()));
        assert!(!format!("{doc:?}").contains("secret-token"));
        doc.submits = 3;
        doc.idempotency.push(IdempotencyRecord {
            key: "k".into(),
            request: "r".into(),
            created: Some("c".into()),
        });
        let public = public_review(&doc, serde_json::value::Serializer).unwrap();
        let stored = serde_json::to_value(&doc).unwrap();
        assert!(stored.get("idempotency").is_some());
        assert_eq!(stored["submits"], 3);
        let mut expected = stored;
        expected.as_object_mut().unwrap().remove("idempotency");
        expected.as_object_mut().unwrap().remove("access_token");
        expected.as_object_mut().unwrap().remove("submits");
        assert_eq!(public, expected);
        let version = serde_json::to_value(ReviewVersion {
            revision: 1,
            review: doc,
        })
        .unwrap();
        assert_eq!(version["review"], public);
    }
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
#[cfg(test)]
mod serde_compat {
    use super::*;
    use serde_json::{json, Value};

    const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling";

    fn author() -> Value {
        json!({"kind": "github", "github_user_id": 7, "login": "octo"})
    }

    fn comment(id: &str, anchor: Value) -> Value {
        json!({
            "id": id,
            "author": author(),
            "content_version": 1,
            "version": 2,
            "body": "looks off",
            "anchor": anchor,
            "replies": [{"id": "r1", "author": author(), "body": "fixed", "created_at": "2026-12-11T00:00:00Z"}],
            "completed": false,
            "created_at": "2026-12-11T00:00:00Z",
            "updated_at": "2026-12-11T00:00:00Z",
        })
    }

    fn git_anchor(source: &str, worktree: Value, quote: Value) -> Value {
        json!({
            "snapshot": {
                "repo": {"id": 42, "name": {"owner": "o", "name": "r"}, "default_branch": "main"},
                "source": source,
                "base_sha": "b".repeat(40),
                "head_sha": "a".repeat(40),
                "merge_base_sha": "c".repeat(40),
                "worktree": worktree,
            },
            "file": {
                "status": "modified",
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "old_id": "d".repeat(40),
                "new_id": "e".repeat(40),
                "old_mode": "100644",
                "new_mode": "100644",
                "additions": 3,
                "deletions": 1,
                "binary": false,
                "large": false,
            },
            "quote": quote,
            "url": "http://localhost/o/r/compare/b...a#c-1",
        })
    }

    fn doc(repository: Option<Value>, target: Value, comments: Vec<Value>) -> Value {
        let mut doc = json!({
            "target": target,
            "generation": "0123456789abcdef0123456789abcdef",
            "url": "http://localhost/review",
            "comments": comments,
            "reviewers": {"7": {"author": author(), "selected": [{"id": "c1", "content_version": 1}]}},
            "created_at": "2026-12-11T00:00:00Z",
            "updated_at": "2026-12-11T00:00:00Z",
        });
        if let Some(repository) = repository {
            doc["repository"] = repository;
        }
        doc
    }

    fn round_trip(stored: Value) -> ReviewDoc {
        let parsed: ReviewDoc = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), stored);
        parsed
    }

    fn repository() -> Option<Value> {
        Some(json!({"id": 42, "name": {"owner": "o", "name": "r"}, "default_branch": "main"}))
    }

    #[test]
    fn stored_git_reviews_round_trip_unchanged() {
        let quote = json!({"side": "new", "start": 3, "end": 4, "text": "a\nb\n", "blob_id": "e".repeat(40)});
        let head = "a".repeat(40);
        let commit = round_trip(doc(
            repository(),
            json!({"kind": "commit", "repo_id": 42, "head_sha": head}),
            vec![
                comment("c1", git_anchor("github", Value::Null, quote.clone())),
                comment("c2", git_anchor("github", Value::Null, Value::Null)),
            ],
        ));
        assert!(commit.repository.is_some());
        assert!(commit.comments.iter().all(|c| c.anchor.git().is_some()));

        round_trip(doc(
            repository(),
            json!({"kind": "local_commit", "repo_id": 42, "head_sha": head}),
            vec![comment(
                "c1",
                git_anchor("local", Value::Null, quote.clone()),
            )],
        ));
        let pin = json!({"mapping": "m", "fingerprint": "f".repeat(64)});
        round_trip(doc(
            repository(),
            json!({"kind": "worktree", "repo_id": 42, "mapping": "m", "head_sha": head, "fingerprint": "f".repeat(64)}),
            vec![comment("c1", git_anchor("local", pin, quote))],
        ));
    }

    #[test]
    fn plan_reviews_round_trip_without_repository() {
        let media = format!("cid:media:pantheon%2Fdaedalus/ayLHiQ/{}", "0".repeat(64));
        let stored = doc(
            None,
            json!({"kind": "plan", "plan_url": PLAN}),
            vec![
                comment(
                    "c1",
                    json!({
                        "plan": {
                            "item_url": format!("{PLAN}/tasks/t1"),
                            "revision": 12,
                            "lines": {"start": 5, "end": 6},
                            "quote": {"start": 5, "end": 6, "text": "five\nsix\n"},
                        },
                        "url": "http://localhost/plan#c-1",
                    }),
                ),
                comment(
                    "c2",
                    json!({"plan": {"item_url": PLAN, "revision": 3}, "url": "http://localhost/plan#c-2"}),
                ),
                comment(
                    "c3",
                    json!({"plan": {"item_url": media}, "url": "http://localhost/plan#c-3"}),
                ),
            ],
        );
        let parsed = round_trip(stored);
        assert!(parsed.repository.is_none());
        let anchors: Vec<_> = parsed
            .comments
            .iter()
            .map(|c| c.anchor.plan().unwrap())
            .collect();
        assert_eq!(anchors[0].revision, Some(12));
        assert_eq!(anchors[0].lines, Some(PlanLines { start: 5, end: 6 }));
        assert_eq!(anchors[0].quote.as_ref().unwrap().text, "five\nsix\n");
        assert!(anchors[1].lines.is_none());
        assert!(anchors[2].revision.is_none());
    }

    const STORED_BEFORE_THE_LEDGER: &str = concat!(
        r#"{"repository":{"id":42,"name":{"owner":"o","name":"r"},"default_branch":"main"},"#,
        r#""target":{"kind":"commit","repo_id":42,"head_sha":"abc"},"generation":"g","#,
        r#""url":"http://localhost/review","comments":[{"id":"c1","#,
        r#""author":{"kind":"github","github_user_id":7,"login":"octo"},"content_version":1,"#,
        r#""version":2,"body":"looks off","anchor":{"plan":{"item_url":"cid:plan:a/b/c","#,
        r#""revision":3},"url":"u"},"replies":[{"id":"r1","#,
        r#""author":{"kind":"machine","principal":"agent"},"body":"fixed","#,
        r#""created_at":"2026-12-11T00:00:00Z"}],"completed":true,"#,
        r#""created_at":"2026-12-11T00:00:00Z","updated_at":"2026-12-11T00:00:00Z"}],"#,
        r#""reviewers":{"7":{"author":{"kind":"github","github_user_id":7,"login":"octo"},"#,
        r#""selected":[{"id":"c1","content_version":1}]}},"created_at":"2026-12-11T00:00:00Z","#,
        r#""updated_at":"2026-12-11T00:00:00Z","submits":3,"#,
        r#""idempotency":[{"key":"k","request":"r","created":"c1"}],"access_token":"t"}"#,
    );

    #[test]
    fn a_record_without_a_ledger_serializes_byte_for_byte_as_before() {
        let doc: ReviewDoc = serde_json::from_str(STORED_BEFORE_THE_LEDGER).unwrap();
        assert_eq!(
            serde_json::to_string(&doc).unwrap(),
            STORED_BEFORE_THE_LEDGER
        );
    }

    /// `ReviewDoc` as versions before the ledger declare it.
    #[derive(Debug, Deserialize)]
    #[allow(dead_code, reason = "only decoding it matters")]
    struct PreviousReviewDoc {
        #[serde(default)]
        repository: Option<Repository>,
        target: ReviewTarget,
        generation: String,
        url: String,
        comments: Vec<ReviewComment>,
        reviewers: BTreeMap<u64, ReviewerReady>,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
        #[serde(default)]
        submits: u64,
        #[serde(default)]
        idempotency: Vec<IdempotencyRecord>,
        #[serde(default)]
        access_token: Option<PlanToken>,
    }

    /// Those versions would drop the send history on their next write, so they must not read it.
    #[test]
    fn versions_before_the_ledger_cannot_decode_a_record_with_one() {
        serde_json::from_str::<PreviousReviewDoc>(STORED_BEFORE_THE_LEDGER).unwrap();
        let mut record: Value = serde_json::from_str(STORED_BEFORE_THE_LEDGER).unwrap();
        record.as_object_mut().unwrap().remove("reviewers");
        record["ledger"] = json!({"submissions": [], "deleted": []});
        let written = serde_json::to_string(&round_trip(record)).unwrap();
        let error = serde_json::from_str::<PreviousReviewDoc>(&written).unwrap_err();
        assert!(
            error.to_string().starts_with("missing field `reviewers`"),
            "{error}"
        );
    }

    #[test]
    fn a_review_with_a_ledger_is_served_with_nobody_ready() {
        let mut doc = test_support::doc();
        doc.reviewers = None;
        doc.ledger = Some(ReviewLedger::default());
        let review = ReviewVersion {
            revision: 1,
            review: doc,
        };
        let public = serde_json::to_value(review).unwrap();
        assert_eq!(public["review"]["reviewers"], json!({}));
        assert!(public["review"].get("ledger").is_none());
    }

    #[test]
    fn plan_anchor_rejects_unknown_fields() {
        let anchor = json!({"plan": {"item_url": PLAN, "revision": 1, "side": "new"}, "url": "u"});
        assert!(serde_json::from_value::<CommentAnchor>(anchor).is_err());
    }
}
