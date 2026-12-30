// SPDX-License-Identifier: MIT OR Apache-2.0

//! `harnx-review wait` on the store directory of a running instance.

use super::{file_plans, file_store, plan_api, review_path, Local, COMPARE};
use crate::{
    nats_auth::fixture::{AuthFixture, SERVICE_USER_ID},
    nats_reviews::fixture::selection,
};
use axum::http::{Method, StatusCode};
use clap::Parser;
use harnx_review::{
    auth::{config::OAuthProvider, BrowserActor},
    model::ReviewTarget,
    reviews::{
        cursor::cursor,
        model::{
            AddReply, DeleteComment, EditComment, ReviewAuthor, ReviewComment, ReviewVersion,
            SelectedComment, SetCompleted, SubmitReview,
        },
    },
    wait::{report, wait, Outcome, WaitArgs, TIMED_OUT_EXIT},
};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

const POLL: Duration = Duration::from_millis(20);
/// The base the feedback's URLs are printed on, unlike the one the review was stored with.
const URL_BASE: &str = "http://127.0.0.1:1/";
const EXE: &str = "/opt/harnx/harnx-review";

struct Fixture {
    f: AuthFixture,
    local: Local,
}

impl Fixture {
    async fn new() -> Self {
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let local = file_store::start(&f).await;
        Self { f, local }
    }

    /// An instance and the comparison of a review with one submitted comment.
    async fn submitted(body: &str) -> (Self, Value) {
        let fx = Self::new().await;
        let comparison = fx.local.comment(body).await;
        fx.local.submit(&comparison).await;
        (fx, comparison)
    }

    async fn review(&self, comparison: &Value) -> ReviewVersion {
        let store = &self.local.runtime.store;
        store.read(&target(comparison)).await.unwrap().unwrap()
    }

    /// Submits `comments` as `user`, who must have written them.
    async fn submit_as(&self, user: u64, comparison: &Value, comments: &[ReviewComment]) {
        let ReviewVersion { revision, review } = self.review(comparison).await;
        let selected = comments.iter().map(|comment| SelectedComment {
            id: comment.id.clone(),
            content_version: comment.content_version,
        });
        let request = SubmitReview {
            generation: review.generation,
            expected_revision: revision,
            selected: selected.collect(),
        };
        let store = &self.local.runtime.store;
        store
            .submit(&target(comparison), &reviewer(user), &request)
            .await
            .unwrap();
    }

    async fn cursor(&self, comparison: &Value) -> String {
        cursor(&self.review(comparison).await.review)
    }

    /// Arguments that wait for a submit after the review's current state.
    async fn since_now(&self, comparison: &Value) -> WaitArgs {
        WaitArgs {
            since: Some(self.cursor(comparison).await),
            ..self.args(comparison)
        }
    }

    fn args(&self, comparison: &Value) -> WaitArgs {
        let ReviewTarget::Commit { repo_id, head_sha } = target(comparison) else {
            unreachable!()
        };
        let repo_id = repo_id.to_string();
        let review = ["--repo-id", &repo_id, "--head-sha", &head_sha];
        args(&file_store::store_dir(&self.f), &review)
    }
}

fn reviewer(github_user_id: u64) -> BrowserActor {
    BrowserActor {
        github_user_id,
        login: format!("user-{github_user_id}"),
    }
}

fn args(store: &Path, review: &[&str]) -> WaitArgs {
    let store = store.to_str().unwrap();
    let base = ["wait", "--store-dir", store, "--url-base", URL_BASE];
    WaitArgs::try_parse_from(base.iter().chain(review)).unwrap()
}

fn target(comparison: &Value) -> ReviewTarget {
    ReviewTarget::Commit {
        repo_id: comparison["snapshot"]["repo"]["id"].as_u64().unwrap(),
        head_sha: comparison["snapshot"]["head_sha"].as_str().unwrap().into(),
    }
}

/// The feedback and cursor `wait` returns, which must come well before its own timeout.
pub(super) async fn feedback(args: &WaitArgs) -> (String, String) {
    let outcome = tokio::time::timeout(Duration::from_secs(30), wait(args, POLL)).await;
    match outcome.expect("wait returns").unwrap() {
        Outcome::Feedback { text, cursor } => (text, cursor),
        Outcome::TimedOut => panic!("timed out"),
    }
}

async fn assert_times_out(mut args: WaitArgs) {
    args.timeout_seconds = 1;
    let outcome = wait(&args, POLL).await.unwrap();
    assert!(matches!(outcome, Outcome::TimedOut));
}

#[tokio::test]
async fn wait_returns_feedback_submitted_before_it_started() {
    let (fx, comparison) = Fixture::submitted("please fix").await;
    let args = fx.args(&comparison);
    let (text, found) = feedback(&args).await;
    assert!(text.contains("please fix"), "{text}");
    assert!(text.contains(URL_BASE), "{text}");
    assert!(!text.contains(&fx.local.base()), "{text}");
    let review = fx.review(&comparison).await.review;
    assert_eq!(found, cursor(&review));

    let outcome = Outcome::Feedback {
        text: text.clone(),
        cursor: found.clone(),
    };
    let (printed, code) = report(&args, Path::new(EXE), &outcome);
    assert_eq!(code, 0);
    let rest = printed.strip_prefix(text.trim_end()).unwrap();
    let lines: Vec<_> = rest.lines().collect();
    let ["", "", cursor_line, _, command] = lines[..] else {
        panic!("{rest}");
    };
    assert_eq!(cursor_line, format!("cursor: {found}"));
    assert!(command.starts_with(&format!("{EXE} wait ")), "{command}");
    assert!(command.contains(&format!("--since {found}")), "{command}");
}

#[tokio::test]
async fn wait_with_the_link_cursor_returns_only_a_later_submit() {
    let fx = Fixture::new().await;
    let comparison = fx.local.comment("a later submit").await;
    let args = fx.since_now(&comparison).await;
    let since = args.since.clone().unwrap();
    let waiting = tokio::spawn(async move { feedback(&args).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    fx.local.submit(&comparison).await;
    let (text, found) = waiting.await.unwrap();
    assert!(text.contains("a later submit"), "{text}");
    assert_ne!(found, since);
}

#[tokio::test]
async fn an_approval_wakes_a_waiter_started_with_the_link_cursor() {
    let fx = Fixture::new().await;
    let (status, comparison) = fx.local.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK, "{comparison}");
    let args = fx.since_now(&comparison).await;
    let waiting = tokio::spawn(async move { feedback(&args).await });
    // The review has no comments, so this selects none.
    fx.local.submit(&comparison).await;
    let (text, found) = waiting.await.unwrap();
    assert!(text.contains("approved"), "{text}");
    let review = fx.review(&comparison).await.review;
    let ready: Vec<_> = review.reviewers.as_ref().unwrap().values().collect();
    assert!(matches!(ready[..], [ready] if ready.selected.is_empty()));
    assert_eq!(found, cursor(&review));
}

/// The command can't be printed for such a path, but the feedback must not be lost.
#[cfg(unix)]
#[test]
fn feedback_is_printed_without_a_command_for_a_path_that_is_not_utf_8() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let args = args(Path::new("/store"), &["--plan-url", "cid:plan:files/0/p"]);
    let args = WaitArgs {
        store_dir: OsStr::from_bytes(b"/tmp/\xff").into(),
        ..args
    };
    let outcome = Outcome::Feedback {
        text: "please fix".into(),
        cursor: "c0".into(),
    };
    let (printed, code) = report(&args, Path::new(EXE), &outcome);
    assert_eq!(code, 0);
    assert!(
        printed.starts_with("please fix\n\ncursor: c0\n"),
        "{printed}"
    );
    assert!(printed.contains("not UTF-8"), "{printed}");
    assert!(!printed.contains(EXE), "{printed}");
}

#[tokio::test]
async fn the_agents_own_reply_and_resolve_do_not_wake_it() {
    let (fx, comparison) = Fixture::submitted("please fix").await;
    let args = fx.since_now(&comparison).await;
    let store = &fx.local.runtime.store;
    let target = target(&comparison);
    let ReviewVersion { review, .. } = fx.review(&comparison).await;
    let id = &review.comments[0].id;
    let reply = AddReply {
        generation: review.generation.clone(),
        version: review.comments[0].version,
        body: "done".into(),
    };
    let agent = ReviewAuthor::Machine {
        principal: "client.1".into(),
    };
    let replied = store
        .reply_submitted(&target, &agent, id, &reply, None)
        .await
        .unwrap();
    let resolve = SetCompleted {
        generation: review.generation.clone(),
        version: replied.review.comments[0].version,
        completed: true,
    };
    let resolved = store.complete_submitted(&target, id, &resolve).await;
    assert!(resolved.unwrap().review.comments[0].completed);
    assert_times_out(args).await;
}

#[tokio::test]
async fn a_human_reply_without_a_submit_does_not_wake_it() {
    let (fx, comparison) = Fixture::submitted("please fix").await;
    let args = fx.since_now(&comparison).await;
    let ReviewVersion { review, .. } = fx.review(&comparison).await;
    let reply = AddReply {
        generation: review.generation,
        version: review.comments[0].version,
        body: "one more thing".into(),
    };
    let human = ReviewAuthor::Github {
        github_user_id: SERVICE_USER_ID,
        login: "service-owner".into(),
    };
    let store = &fx.local.runtime.store;
    store
        .reply(
            &target(&comparison),
            &human,
            &review.comments[0].id,
            &reply,
            None,
        )
        .await
        .unwrap();
    assert_times_out(args).await;
}

/// Editing a submitted comment withdraws the submit until the reviewer submits again. The
/// review then has no feedback, which must not be reported as an approval.
#[tokio::test]
async fn a_withdrawn_submit_does_not_wake_it() {
    let (fx, comparison) = Fixture::submitted("please fix").await;
    let args = fx.since_now(&comparison).await;
    let ReviewVersion { review, .. } = fx.review(&comparison).await;
    let request = json!({
        "generation": review.generation,
        "content_version": review.comments[0].content_version,
        "body": "please fix this",
    });
    let path = review_path(&comparison, &format!("/comments/{}", review.comments[0].id));
    let headers = fx.local.write_headers();
    let (status, edited) = fx.local.send(Method::PATCH, &path, &headers, request).await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["review"]["reviewers"], json!({}));
    assert_times_out(args.clone()).await;

    fx.local.submit(&comparison).await;
    let (text, _) = feedback(&args).await;
    assert!(text.contains("please fix this"), "{text}");
}

/// A new comment withdraws the submit too, and the next one may select the same comments.
#[tokio::test]
async fn submitting_the_same_selection_again_wakes_it() {
    let (fx, comparison) = Fixture::submitted("please fix").await;
    let args = fx.since_now(&comparison).await;
    let selected = fx.review(&comparison).await.review.comments;
    fx.local.comment("still a draft").await;
    let withdrawn = fx.review(&comparison).await.review.reviewers;
    assert!(withdrawn.unwrap().is_empty());

    fx.submit_as(SERVICE_USER_ID, &comparison, &selected).await;
    let (text, found) = feedback(&args).await;
    assert!(text.contains("please fix"), "{text}");
    assert!(!text.contains("still a draft"), "{text}");
    assert_ne!(Some(found), args.since);
}

/// The other reviewer's feedback was already returned.
#[tokio::test]
async fn one_of_two_reviewers_withdrawing_does_not_wake_it() {
    let (fx, comparison) = Fixture::submitted("please fix").await;
    let other = SERVICE_USER_ID + 1;
    fx.submit_as(other, &comparison, &[]).await;
    let args = fx.since_now(&comparison).await;
    fx.local.comment("one more").await;
    let review = fx.review(&comparison).await.review;
    let ready: Vec<_> = review.reviewers.unwrap().into_keys().collect();
    assert_eq!(ready, [other]);
    assert_times_out(args).await;
}

#[tokio::test]
async fn only_a_submit_changes_the_cursor() {
    let (fx, comparison) = Fixture::submitted("please fix").await;
    let since = fx.cursor(&comparison).await;
    let (store, target) = (&fx.local.runtime.store, target(&comparison));
    let actor = reviewer(SERVICE_USER_ID);
    let ReviewVersion { revision, review } = fx.review(&comparison).await;
    let (generation, comment) = (review.generation, &review.comments[0]);

    // As when the reply to the submit was lost and the browser sends it again.
    fx.submit_as(SERVICE_USER_ID, &comparison, &review.comments)
        .await;
    assert_eq!(fx.review(&comparison).await.revision, revision);
    assert_eq!(fx.cursor(&comparison).await, since);

    let reply = AddReply {
        generation: generation.clone(),
        version: comment.version,
        body: "done".into(),
    };
    let author = ReviewAuthor::from(&actor);
    let replied = store.reply(&target, &author, &comment.id, &reply, None);
    let version = replied.await.unwrap().version.review.comments[0].version;
    assert_eq!(fx.cursor(&comparison).await, since);

    let resolve = SetCompleted {
        generation: generation.clone(),
        version,
        completed: true,
    };
    let resolved = store.complete(&target, &actor, &comment.id, &resolve).await;
    assert_eq!(cursor(&resolved.unwrap().review), since);

    let edit = EditComment {
        generation: generation.clone(),
        content_version: comment.content_version,
        body: "please fix this".into(),
    };
    let edited = store.edit_comment(&target, &actor, &comment.id, &edit);
    let edited = edited.await.unwrap().review;
    assert!(edited.reviewers.as_ref().unwrap().is_empty());
    assert_eq!(cursor(&edited), since);

    let delete = DeleteComment {
        generation,
        content_version: edited.comments[0].content_version,
    };
    let deleted = store.delete_comment(&target, &actor, &comment.id, &delete);
    let deleted = deleted.await.unwrap().review;
    assert!(deleted.comments.is_empty());
    assert_eq!(cursor(&deleted), since);
}

#[tokio::test]
async fn two_waiters_on_one_review_both_get_it() {
    let fx = Fixture::new().await;
    let comparison = fx.local.comment("for both").await;
    let args = fx.since_now(&comparison).await;
    let ((first, _), (second, _), ()) = tokio::join!(
        feedback(&args),
        feedback(&args),
        fx.local.submit(&comparison)
    );
    assert!(first.contains("for both"), "{first}");
    assert_eq!(first, second);
}

#[tokio::test]
async fn wait_times_out_with_its_own_exit_code() {
    let store = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let mut args = args(store.path(), &["--repo-id", "1", "--head-sha", &head]);
    args.timeout_seconds = 0;
    let outcome = wait(&args, POLL).await.unwrap();
    assert!(matches!(outcome, Outcome::TimedOut));
    let (printed, code) = report(&args, Path::new(EXE), &outcome);
    assert_eq!((code, TIMED_OUT_EXIT), (3, 3));
    assert!(printed.contains("Run the same command again"), "{printed}");
}

#[tokio::test]
async fn wait_returns_plan_feedback() {
    let fx = file_plans::Fixture::linked().await;
    let (generation, revision) = plan_api::draft_basis(&fx.view().await, &fx.note);
    let review = fx.note_comment(&generation, revision).await;
    let request = json!({
        "generation": generation,
        "expected_revision": review["revision"],
        "selected": selection(plan_api::comments(&review)),
    });
    let (status, submitted) = fx.post("/submit", request).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");

    let plan = fx.plan.to_string();
    let args = args(&file_store::store_dir(&fx.f), &["--plan-url", &plan]);
    let (text, _) = feedback(&args).await;
    let body = submitted["review"]["comments"][0]["body"].as_str().unwrap();
    for expected in [plan.as_str(), body, "Line two.", URL_BASE] {
        assert!(text.contains(expected), "missing {expected:?} in {text}");
    }
    assert!(!text.contains("current revision"), "{text}");

    // Only a reader of the registered files can tell that one changed.
    std::fs::write(file_plans::note_path(&fx.f), "Rewritten.\n").unwrap();
    let (text, _) = feedback(&args).await;
    assert!(text.contains("changed since"), "{text}");
}
