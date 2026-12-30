// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `reviews` tools and `wait` on a review with a ledger, while reviewers have changes they
//! haven't submitted.

use super::{
    file_store::only_record,
    standalone_tools::{commit_target, first_comment, review_args, wait_args, with, Session},
    tools::message,
    wait::feedback,
};
use crate::{
    nats_auth::fixture::{AuthFixture, SERVICE_USER_ID},
    submissions::desk::submit_of_all_unsent,
};
use axum::http::{Method, StatusCode};
use harnx_review::{
    auth::{config::OAuthProvider, BrowserActor},
    model::ReviewTarget,
    reviews::{
        bucket::KvBucket,
        model::{
            AddReply, DeleteComment, EditComment, ReviewAuthor, ReviewDoc, SelectedComment,
            SetCompleted, SubmitReview,
        },
        ReviewPolicy, ReviewStore, SubmissionReviews,
    },
};
use serde_json::{json, Value};
use std::sync::Arc;

/// In every message that a reviewer hasn't submitted, and nowhere else.
const UNSENT: &str = "UNSENT";
const OTHER_USER: u64 = 7;
const DRAFT: &str = "unseen-draft";

/// A linked session and the review it's linked to. Two reviewers each submitted a comment and a
/// reply to the other's before the review was upgraded.
struct Reviewed {
    session: Session,
    linked: Value,
    target: ReviewTarget,
    /// Stores new reviews with a ledger, and saves the upgrade of older ones with its next write.
    store: Arc<ReviewStore>,
    _f: AuthFixture,
}

impl Reviewed {
    async fn new() -> Self {
        let reviewed = Self::commented().await;
        reviewed.submit_both().await;
        reviewed.upgrade().await;
        reviewed
    }

    /// One comment that nobody has submitted, in a review without a ledger.
    async fn commented() -> Self {
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let session = Session::start(&f).await;
        let linked = session.link().await;
        session.local.comment("comment by the first").await;
        let runtime = &session.local.runtime;
        let policy = ReviewPolicy {
            submission_reviews: SubmissionReviews::All,
            ..Default::default()
        };
        let store = ReviewStore::open_files(runtime.file_store.as_ref().unwrap(), policy).unwrap();
        Self {
            target: commit_target(&linked),
            session,
            linked,
            store,
            _f: f,
        }
    }

    /// The part that happens before there is a ledger.
    async fn submit_both(&self) {
        let old = &self.session.local.runtime.store;
        self.copy_first_comment("second", "comment by the second")
            .await;
        for (index, user) in [(0, OTHER_USER), (1, SERVICE_USER_ID)] {
            let comment = &self.stored().await.comments[index];
            let reply = AddReply {
                generation: self.generation(),
                version: comment.version,
                body: format!("reply {index} from the other"),
            };
            let author = ReviewAuthor::from(&reviewer(user));
            let replied = old.reply(&self.target, &author, &comment.id, &reply, None);
            replied.await.unwrap();
        }
        for (index, user) in [(0, SERVICE_USER_ID), (1, OTHER_USER)] {
            let version = old.read(&self.target).await.unwrap().unwrap();
            let comment = &version.review.comments[index];
            let request = SubmitReview {
                generation: self.generation(),
                expected_revision: version.revision,
                selected: vec![SelectedComment {
                    id: comment.id.clone(),
                    content_version: comment.content_version,
                }],
            };
            let actor = reviewer(user);
            let submitted = old.submit(&self.target, &actor, &request);
            submitted.await.unwrap();
        }
    }

    /// Adds a copy of the first comment by the other reviewer, straight into the stored record.
    async fn copy_first_comment(&self, id: &str, body: &str) {
        let files = self.session.local.runtime.file_store.as_ref().unwrap();
        let documents = files.bucket("documents", 512 * 1024).unwrap();
        let (key, mut record, documents) = only_record(documents).await;
        let comments = record["comments"].as_array_mut().unwrap();
        let mut comment = comments[0].clone();
        comment["id"] = json!(id);
        comment["body"] = json!(body);
        comment["author"] = json!(ReviewAuthor::from(&reviewer(OTHER_USER)));
        comment["replies"] = json!([]);
        comments.push(comment);
        let record = record.to_string().into();
        documents.put(&key, record).await.unwrap();
    }

    /// The first write by a store that uses ledgers, here an edit, saves the review with one.
    async fn upgrade(&self) {
        self.copy_first_comment(DRAFT, "draft").await;
        self.edit(OTHER_USER, DRAFT, &format!("{UNSENT} draft"))
            .await;
        assert!(self.stored().await.ledger.is_some());
    }

    async fn stored(&self) -> ReviewDoc {
        let store = &self.session.local.runtime.store;
        store.read(&self.target).await.unwrap().unwrap().review
    }

    fn generation(&self) -> String {
        self.linked["generation"].as_str().unwrap().into()
    }

    async fn version(&self, id: &str) -> u64 {
        let review = self.stored().await;
        let mut comments = review.comments.iter();
        comments.find(|comment| comment.id == id).unwrap().version
    }

    async fn edit(&self, user: u64, id: &str, body: &str) {
        let review = self.stored().await;
        let mut comments = review.comments.iter();
        let comment = comments.find(|comment| comment.id == id).unwrap();
        let request = EditComment {
            generation: self.generation(),
            content_version: comment.content_version,
            body: body.into(),
        };
        let actor = reviewer(user);
        let edited = self.store.edit_comment(&self.target, &actor, id, &request);
        edited.await.unwrap();
    }

    async fn reply(&self, user: u64, id: &str) {
        let request = AddReply {
            generation: self.generation(),
            version: self.version(id).await,
            body: format!("{UNSENT} reply by {user}"),
        };
        let author = ReviewAuthor::from(&reviewer(user));
        let replied = self.store.reply(&self.target, &author, id, &request, None);
        replied.await.unwrap();
    }

    async fn complete(&self, user: u64, id: &str) {
        let request = SetCompleted {
            generation: self.generation(),
            version: self.version(id).await,
            completed: true,
        };
        let actor = reviewer(user);
        let completed = self.store.complete(&self.target, &actor, id, &request);
        completed.await.unwrap();
    }

    async fn delete(&self, user: u64, id: &str, content_version: u64) {
        let request = DeleteComment {
            generation: self.generation(),
            content_version,
        };
        let actor = reviewer(user);
        let deleted = self
            .store
            .delete_comment(&self.target, &actor, id, &request);
        deleted.await.unwrap();
    }

    /// The service user submits everything they have unsent, from their page.
    async fn submit_from_page(&self) {
        let ReviewTarget::Commit { repo_id, head_sha } = &self.target else {
            unreachable!("the linked review is of a commit");
        };
        let local = &self.session.local;
        let path = format!("/api/reviews/{repo_id}/{head_sha}");
        let (_, loaded) = local.get(&path).await;
        let mut request = submit_of_all_unsent(&loaded, SERVICE_USER_ID, ("comment", ""));
        request["generation"] = json!(self.generation());
        let mut headers = local.write_headers();
        headers.insert("idempotency-key", "from-page".parse().unwrap());
        let path = format!("{path}/submissions");
        let (status, answer) = local.send(Method::POST, &path, &headers, request).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }

    /// Arguments that name the linked review and a comment.
    fn about(&self, id: &str, version: u64) -> Value {
        let review = with(review_args(&self.linked), "comment_id", json!(id));
        with(review, "version", json!(version))
    }

    async fn read(&self) -> Value {
        let read = self
            .session
            .call("reviews_feedback", review_args(&self.linked));
        read.await.unwrap()
    }

    /// The feedback, and the ids of its two threads.
    async fn read_both(&self) -> (Value, [String; 2]) {
        let read = self.read().await;
        let id = |index: usize| read["comments"][index]["id"].as_str().unwrap().to_owned();
        let ids = [id(0), id(1)];
        (read, ids)
    }

    async fn refused(&self, tool: &str, args: Value) -> String {
        message(self.session.call(tool, args).await)
    }
}

fn reviewer(github_user_id: u64) -> BrowserActor {
    BrowserActor {
        github_user_id,
        login: format!("user-{github_user_id}"),
    }
}

#[tokio::test]
async fn an_agent_answers_what_it_read_while_reviewers_edit_and_reply() {
    let reviewed = Reviewed::new().await;
    let session = &reviewed.session;
    let read = reviewed.read().await;
    let mut args = first_comment(review_args(&reviewed.linked), &read);
    let id = args["comment_id"].as_str().unwrap().to_owned();

    reviewed.edit(SERVICE_USER_ID, &id, "UNSENT edit").await;
    let reply = with(args.clone(), "body", json!("fixed"));
    let replied = session.call("reviews_reply", reply).await.unwrap();
    // Unsent again between the agent's two writes.
    reviewed.reply(OTHER_USER, &id).await;
    let before_reply = args.clone();
    args["version"] = replied["version"].clone();
    let resolved = session.call("reviews_resolve", args.clone()).await.unwrap();

    let read = reviewed.read().await;
    let thread = &read["comments"][0];
    assert_eq!(thread["body"], "comment by the first");
    assert_eq!(thread["completed"], true);
    assert_eq!(thread["version"], resolved["version"]);
    let replies = thread["replies"].as_array().unwrap();
    let bodies: Vec<_> = replies.iter().map(|reply| &reply["body"]).collect();
    assert_eq!(bodies, ["reply 0 from the other", "fixed"]);

    // Its own write was visible, so the version from before it is old now.
    let refused = reviewed.refused("reviews_resolve", before_reply).await;
    assert!(refused.starts_with("review_conflict"), "{refused}");
}

#[tokio::test]
async fn a_change_the_agent_can_see_still_conflicts() {
    let reviewed = Reviewed::new().await;
    let read = reviewed.read().await;
    let args = first_comment(review_args(&reviewed.linked), &read);
    let id = args["comment_id"].as_str().unwrap();
    reviewed.complete(OTHER_USER, id).await;
    let reply = with(args, "body", json!("fixed"));
    let refused = reviewed.refused("reviews_reply", reply).await;
    assert!(refused.starts_with("review_conflict"), "{refused}");
}

#[tokio::test]
async fn a_review_with_only_drafts_is_not_ready_and_a_new_link_still_waits() {
    let reviewed = Reviewed::commented().await;
    reviewed.upgrade().await;
    let read = reviewed.read().await;
    assert_eq!(
        (&read["ready"], &read["comments"]),
        (&json!(false), &json!([]))
    );
    let relinked = reviewed.session.link().await;
    assert!(wait_args(&relinked).since.is_some());
    assert_eq!(relinked["wait_args"], reviewed.linked["wait_args"]);
}

/// The feedback itself is checked in more detail next to the code that makes it. This goes
/// through the tools and `wait`, and includes their errors.
#[tokio::test]
async fn tools_and_wait_never_show_unsent_text() {
    let reviewed = Reviewed::new().await;
    let (_, [first, second]) = reviewed.read_both().await;
    for (author, other, id) in [
        (SERVICE_USER_ID, OTHER_USER, &first),
        (OTHER_USER, SERVICE_USER_ID, &second),
    ] {
        reviewed.edit(author, id, &format!("{UNSENT} edit")).await;
        reviewed.reply(other, id).await;
        reviewed.reply(author, id).await;
    }
    let args = review_args(&reviewed.linked);
    let page = with(args.clone(), "byte_offset", json!(0));
    let one = with(args, "comment_id", json!(second));
    let session = &reviewed.session;
    let whole = reviewed.read().await;
    let paged = session.call("reviews_feedback", page).await.unwrap();
    let one = session.call("reviews_feedback", one).await.unwrap();
    let relinked = session.link().await;
    let (waited, _) = feedback(&wait_args(&reviewed.linked)).await;
    let all = [
        "comment by the first",
        "reply 0 from the other",
        "comment by the second",
        "reply 1 from the other",
    ];
    for (text, sent) in [
        (whole.to_string(), &all[..]),
        (paged["text"].as_str().unwrap().to_owned(), &all[..]),
        (one.to_string(), &all[2..]),
        (waited, &[all[0], all[2]][..]),
        (relinked.to_string(), &[][..]),
    ] {
        let found: Vec<_> = sent.iter().map(|sent| text.find(sent)).collect();
        assert!(found.iter().all(Option::is_some), "{text}");
        assert!(found.is_sorted(), "{text}");
        assert!(!text.contains(UNSENT) && !text.contains(DRAFT), "{text}");
    }
    assert_eq!(whole["comments"].as_array().unwrap().len(), 2);
    assert_eq!(
        (&whole["ready"], &paged["ready"]),
        (&json!(true), &json!(true))
    );
    // Feedback the session may have missed: its new command must not skip it.
    assert_eq!(wait_args(&relinked).since, None);

    // Deleted while its last edit is unsent.
    reviewed.delete(OTHER_USER, &second, 2).await;
    let version = whole["comments"][0]["version"].as_u64().unwrap();
    for (id, version, code) in [
        (first.as_str(), version + 1, "review_conflict"),
        (&second, version, "comment_deleted"),
        (DRAFT, version, "comment_not_submitted"),
    ] {
        let args = reviewed.about(id, version);
        let reply = with(args.clone(), "body", json!("fixed"));
        for refused in [
            reviewed.refused("reviews_reply", reply).await,
            reviewed.refused("reviews_resolve", args).await,
        ] {
            assert!(refused.starts_with(code), "{refused}");
            assert!(!refused.contains(UNSENT), "{refused}");
        }
    }
}

/// Both reviewers have an edit and replies to submit, and only one submits.
#[tokio::test]
async fn wait_and_tools_hold_back_the_other_reviewers_text_after_one_submits() {
    let reviewed = Reviewed::new().await;
    let (read, [first, second]) = reviewed.read_both().await;
    reviewed
        .edit(SERVICE_USER_ID, &first, "NOW SENT edit")
        .await;
    reviewed
        .edit(OTHER_USER, &second, &format!("{UNSENT} edit"))
        .await;
    for id in [&first, &second] {
        reviewed.reply(OTHER_USER, id).await;
    }
    let relinked = reviewed.session.link().await;
    reviewed.submit_from_page().await;

    let (waited, _) = feedback(&wait_args(&relinked)).await;
    let whole = reviewed.read().await.to_string();
    for text in [&waited, &whole] {
        assert!(text.contains("NOW SENT edit"), "{text}");
        assert!(text.contains("comment by the second"), "{text}");
        assert!(!text.contains(UNSENT) && !text.contains(DRAFT), "{text}");
    }
    // The version read before the submit is refused without saying what else there is.
    let version = read["comments"][0]["version"].as_u64().unwrap();
    let refused = reviewed.refused("reviews_resolve", reviewed.about(&first, version));
    let refused = refused.await;
    assert!(refused.starts_with("review_conflict"), "{refused}");
    assert!(!refused.contains(UNSENT), "{refused}");
}
