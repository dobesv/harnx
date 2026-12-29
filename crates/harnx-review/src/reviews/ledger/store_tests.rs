// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which format reviews are stored in, and what happens to one with a ledger while the rules for
//! changing it aren't there yet.

use super::tests::{agent, reply, reviewer, thread};
use crate::{
    auth::BrowserActor,
    error::Error,
    model::{Repository, ReviewTarget},
    reviews::{
        agent_view::agent_view,
        bucket::files::FileStore,
        model::{
            AddReply, CommentAnchor, DeleteComment, EditComment, ReviewAuthor, SetCompleted,
            SubmitReview,
        },
        mutation::NewComment,
        validation::target_key,
        ReviewPolicy, ReviewStore, SubmissionReviews,
    },
};
use serde_json::{json, Value};
use std::sync::Arc;

const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/p";
const GENERATION: &str = "0123456789abcdef0123456789abcdef";
const URL: &str = "http://localhost/review";

struct Fixture {
    store: Arc<ReviewStore>,
    _dir: tempfile::TempDir,
}
impl Fixture {
    fn switched(submission_reviews: SubmissionReviews) -> Self {
        let policy = ReviewPolicy {
            submission_reviews,
            ..Default::default()
        };
        Self::with_policy(policy)
    }
    fn with_policy(policy: ReviewPolicy) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let files = FileStore::open(dir.path(), policy.retention).unwrap();
        let store = ReviewStore::open_files(&files, policy).unwrap();
        Self { store, _dir: dir }
    }
    async fn write(&self, record: &Value) {
        let key = target_key(&plan()).unwrap();
        self.store.docs.put(&key, record).await.unwrap();
    }
    async fn stored_text(&self, target: &ReviewTarget) -> String {
        let key = target_key(target).unwrap();
        let entry = self.store.docs.entry(&key).await.unwrap().unwrap();
        String::from_utf8(entry.value.unwrap().to_vec()).unwrap()
    }
    async fn stored(&self) -> Value {
        serde_json::from_str(&self.stored_text(&plan()).await).unwrap()
    }
    async fn add_comment(&self, generation: &str) -> crate::error::Result<Option<String>> {
        let new = NewComment {
            generation,
            body: "new comment",
            anchor: anchor(),
            idempotency: None,
        };
        let created = self.store.create_comment(&plan(), &actor(), new).await?;
        Ok(created.1)
    }
}

fn plan() -> ReviewTarget {
    ReviewTarget::Plan {
        plan_url: PLAN.into(),
    }
}

fn actor() -> BrowserActor {
    BrowserActor {
        github_user_id: 5,
        login: "user5".into(),
    }
}

fn anchor() -> CommentAnchor {
    let anchor = json!({"plan": {"item_url": PLAN, "revision": 3}, "url": "http://h/#c"});
    serde_json::from_value(anchor).unwrap()
}

/// A stored plan review from before the ledger, in which reviewer 5 submitted `sent`.
fn old_record() -> Value {
    let now = chrono::Utc::now();
    json!({
        "target": {"kind": "plan", "plan_url": PLAN},
        "generation": GENERATION, "url": URL,
        "comments": [
            thread("sent", json!({"replies": [reply("r1", agent(), None)]})),
            thread("draft", json!({})),
        ],
        "reviewers": {
            "5": {"author": reviewer(5), "selected": [{"id": "sent", "content_version": 2}]},
        },
        "created_at": now, "updated_at": now, "submits": 1, "access_token": "t",
    })
}

/// [`old_record`] with a ledger.
fn ledger_record() -> Value {
    let mut record = old_record();
    record.as_object_mut().unwrap().remove("reviewers");
    record["comments"][0]["sent"] = json!({"content_version": 2, "first": 1, "last": 1});
    record["ledger"] = json!({
        "submissions": [
            {"number": 1, "author": reviewer(5), "verdict": "comment", "threads": 1},
        ],
        "deleted": [],
    });
    record
}

fn refused(error: Error) -> (u16, &'static str, &'static str) {
    (error.status.as_u16(), error.code, error.message)
}

/// The whole path a page takes, checked as text against what versions before the ledger wrote.
#[tokio::test]
async fn switched_off_reviews_are_stored_exactly_as_before() {
    let fx = Fixture::with_policy(ReviewPolicy::default());
    let opened = fx.store.open_plan_review(&plan(), URL).await.unwrap();
    let generation = opened.review.generation;
    let id = fx.add_comment(&generation).await.unwrap().unwrap();
    let version = fx.store.read(&plan()).await.unwrap().unwrap();
    let request = json!({
        "generation": generation, "expected_revision": version.revision,
        "selected": [{"id": id, "content_version": 1}],
    });
    let request: SubmitReview = serde_json::from_value(request).unwrap();
    let submitted = fx.store.submit(&plan(), &actor(), &request).await.unwrap();
    let add = AddReply {
        generation: generation.clone(),
        version: 1,
        body: "done".into(),
    };
    let machine = ReviewAuthor::Machine {
        principal: "agent".into(),
    };
    let replied = fx.store.reply(&plan(), &machine, &id, &add, None).await;
    let doc = replied.unwrap().review;
    assert_eq!(submitted.review.submits, 1);
    let comment = &doc.comments[0];
    let times = [
        comment.created_at,
        comment.updated_at,
        doc.created_at,
        doc.updated_at,
        comment.replies[0].created_at,
    ];
    let [created, updated, opened, written, replied] =
        times.map(|time| serde_json::to_string(&time).unwrap());
    let reply_id = &comment.replies[0].id;
    let token = doc.access_token.as_ref().unwrap().expose();
    let expected = [
        r#"{"target":{"kind":"plan","plan_url":"cid:plan:pantheon%2Fdaedalus/ayLHiQ/p"},"#,
        &format!(r#""generation":"{generation}","url":"http://localhost/review","#),
        &format!(r#""comments":[{{"id":"{id}","#),
        r#""author":{"kind":"github","github_user_id":5,"login":"user5"},"#,
        r#""content_version":1,"version":2,"body":"new comment","#,
        r#""anchor":{"plan":{"item_url":"cid:plan:pantheon%2Fdaedalus/ayLHiQ/p","revision":3},"#,
        r#""url":"http://h/#c"},"#,
        &format!(r#""replies":[{{"id":"{reply_id}","#),
        r#""author":{"kind":"machine","principal":"agent"},"body":"done","#,
        &format!(r#""created_at":{replied}}}],"completed":false,"#),
        &format!(r#""created_at":{created},"updated_at":{updated}}}],"#),
        r#""reviewers":{"5":{"author":{"kind":"github","github_user_id":5,"login":"user5"},"#,
        &format!(r#""selected":[{{"id":"{id}","content_version":1}}]}}}},"#),
        &format!(r#""created_at":{opened},"updated_at":{written},"#),
        &format!(r#""submits":1,"access_token":"{token}"}}"#),
    ]
    .concat();
    assert_eq!(fx.stored_text(&plan()).await, expected);
}

#[tokio::test]
async fn opening_creates_a_ledger_only_for_the_kinds_switched_on() {
    let commit: ReviewTarget = serde_json::from_value(
        json!({"kind": "commit", "repo_id": 42, "head_sha": "a".repeat(40)}),
    )
    .unwrap();
    let repository: Repository = serde_json::from_value(
        json!({"id": 42, "name": {"owner": "o", "name": "r"}, "default_branch": "main"}),
    )
    .unwrap();
    for (switch, plan_has_ledger, commit_has_ledger) in [
        (SubmissionReviews::None, false, false),
        (SubmissionReviews::Plans, true, false),
        (SubmissionReviews::All, true, true),
    ] {
        let fx = Fixture::switched(switch);
        fx.store.open_plan_review(&plan(), URL).await.unwrap();
        fx.store
            .open_review(&commit, &repository, URL)
            .await
            .unwrap();
        for (target, has_ledger) in [
            (plan(), plan_has_ledger),
            (commit.clone(), commit_has_ledger),
        ] {
            let record: Value = serde_json::from_str(&fx.stored_text(&target).await).unwrap();
            let empty = json!({"submissions": [], "deleted": []});
            let formats = (record.get("reviewers"), record.get("ledger"));
            let none_ready = json!({});
            let expected = if has_ledger {
                (None, Some(&empty))
            } else {
                (Some(&none_ready), None)
            };
            assert_eq!(formats, expected, "{switch:?} {target:?}");
        }
    }
}

#[tokio::test]
async fn an_old_record_is_upgraded_in_memory_and_saved_by_the_next_write() {
    let fx = Fixture::switched(SubmissionReviews::Plans);
    let old = old_record();
    fx.write(&old).await;
    let read = fx.store.read(&plan()).await.unwrap().unwrap().review;
    let opened = fx
        .store
        .open_plan_review(&plan(), URL)
        .await
        .unwrap()
        .review;
    let expected = ledger_record();
    for doc in [read, opened] {
        let doc = serde_json::to_value(doc).unwrap();
        assert_eq!(doc["ledger"], expected["ledger"]);
        assert_eq!(doc["comments"], expected["comments"]);
        assert!(doc.get("reviewers").is_none());
    }
    fx.store.sweep().await.unwrap();
    assert_eq!(fx.stored().await, old);

    fx.add_comment(GENERATION).await.unwrap();
    let saved = fx.stored().await;
    assert_eq!(saved["ledger"], expected["ledger"]);
    assert_eq!(saved["comments"][0], expected["comments"][0]);
    assert_eq!(saved["comments"][1], expected["comments"][1]);
    assert_eq!(saved["submits"], 1);
    assert!(saved.get("reviewers").is_none());
}

#[tokio::test]
async fn an_old_record_of_a_kind_that_is_off_stays_old() {
    let fx = Fixture::switched(SubmissionReviews::None);
    fx.write(&old_record()).await;
    fx.add_comment(GENERATION).await.unwrap();
    let saved = fx.stored().await;
    assert!(saved.get("ledger").is_none());
    // As before, adding a comment withdraws the reviewer.
    assert_eq!(saved["reviewers"], json!({}));
}

#[tokio::test]
async fn a_record_with_a_ledger_keeps_it_when_its_kind_is_off() {
    let fx = Fixture::switched(SubmissionReviews::None);
    let record = ledger_record();
    fx.write(&record).await;
    fx.store.open_plan_review(&plan(), URL).await.unwrap();
    fx.add_comment(GENERATION).await.unwrap();
    let saved = fx.stored().await;
    assert_eq!(saved["ledger"], record["ledger"]);
    assert_eq!(saved["comments"][0], record["comments"][0]);
    assert_eq!(saved["comments"].as_array().unwrap().len(), 3);
    assert!(saved.get("reviewers").is_none());
}

#[tokio::test]
async fn a_record_with_both_or_neither_format_is_refused_and_kept() {
    let mut both = ledger_record();
    both["reviewers"] = json!({});
    let mut neither = old_record();
    neither.as_object_mut().unwrap().remove("reviewers");
    for mut record in [both, neither] {
        // Old enough to be swept if it could be read.
        record["updated_at"] = json!("2020-01-01T00:00:00Z");
        for switch in [SubmissionReviews::None, SubmissionReviews::All] {
            let fx = Fixture::switched(switch);
            fx.write(&record).await;
            let errors = [
                fx.store.read(&plan()).await.unwrap_err(),
                fx.store.open_plan_review(&plan(), URL).await.unwrap_err(),
                fx.add_comment(GENERATION).await.unwrap_err(),
            ];
            for error in errors {
                assert_eq!(
                    refused(error),
                    (
                        503,
                        "review_unavailable",
                        "stored review must have exactly one of `reviewers` and `ledger`"
                    )
                );
            }
            fx.store.sweep().await.unwrap();
            assert_eq!(fx.stored().await, record);
        }
    }
}

#[tokio::test]
async fn expired_records_of_either_format_are_swept() {
    for mut record in [old_record(), ledger_record()] {
        record["updated_at"] = json!("2020-01-01T00:00:00Z");
        let fx = Fixture::switched(SubmissionReviews::Plans);
        fx.write(&record).await;
        fx.store.sweep().await.unwrap();
        let key = target_key(&plan()).unwrap();
        let entry = fx.store.docs.entry(&key).await.unwrap();
        assert!(entry.is_none_or(|entry| !entry.is_live()));
    }
}

/// These writes don't know the rules for a review with a ledger yet, so they must not touch it.
#[tokio::test]
async fn writes_that_do_not_know_the_ledger_refuse_it_and_change_nothing() {
    let fx = Fixture::switched(SubmissionReviews::Plans);
    let record = ledger_record();
    fx.write(&record).await;
    let revision = fx.store.read(&plan()).await.unwrap().unwrap().revision;
    let (store, target, actor) = (&fx.store, plan(), actor());
    let generation = || GENERATION.to_owned();
    let edit = EditComment {
        generation: generation(),
        content_version: 2,
        body: "changed".into(),
    };
    let delete = DeleteComment {
        generation: generation(),
        content_version: 2,
    };
    let submit = SubmitReview {
        generation: generation(),
        expected_revision: revision,
        selected: Vec::new(),
    };
    let reply = AddReply {
        generation: generation(),
        version: 5,
        body: "reply".into(),
    };
    let complete = SetCompleted {
        generation: generation(),
        version: 5,
        completed: true,
    };
    let human = ReviewAuthor::from(&actor);
    let browser = [
        store.edit_comment(&target, &actor, "sent", &edit).await,
        store.delete_comment(&target, &actor, "sent", &delete).await,
        store.submit(&target, &actor, &submit).await,
        store.reply(&target, &human, "sent", &reply, None).await,
        store.complete(&target, "sent", &complete).await,
    ];
    for result in browser {
        let (status, code, _) = refused(result.unwrap_err());
        assert_eq!((status, code), (400, "page_outdated"));
    }
    let machine = ReviewAuthor::Machine {
        principal: "agent".into(),
    };
    let agent = [
        store
            .reply_submitted(&target, &machine, "sent", &reply, None)
            .await,
        store.complete_submitted(&target, "sent", &complete).await,
    ];
    for result in agent {
        let (status, code, _) = refused(result.unwrap_err());
        assert_eq!((status, code), (404, "comment_not_submitted"));
    }
    assert_eq!(fx.stored().await, record);
}

#[tokio::test]
async fn agents_see_nothing_of_a_review_with_a_ledger() {
    let fx = Fixture::switched(SubmissionReviews::Plans);
    fx.write(&old_record()).await;
    let doc = fx.store.read(&plan()).await.unwrap().unwrap().review;
    let view = agent_view(&doc);
    assert!(view.reviewers.is_empty());
    assert!(view.threads.is_empty());
}
