// SPDX-License-Identifier: MIT OR Apache-2.0

//! The production webhook router over real HTTP: what it rejects before touching the
//! watch bucket, and that an accepted delivery makes the next wake poll the watch.

use super::super::{Env, Session, PR_URL};
use crate::{fetch::world_with, mock::Mock, mock::Pr};
use async_nats::jetstream;
use chrono::Duration;
use harnx_blob_store::pr_watches::{PrWatches, PR_WATCHES_BUCKET};
use harnx_github_pr_tools::{
    poller::PollOutcome,
    watch::Clock,
    webhook::{router, WebhookState, MAX_BODY_BYTES, WEBHOOK_PATH},
};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::StatusCode;
use serde_json::{json, Value};
use sha2::Sha256;
use std::sync::Arc;

const SECRET: &[u8] = b"webhook-test-secret";
const OTHER_PR_URL: &str = "https://github.com/o/s/pull/7";

/// How a test delivery is signed.
#[derive(Clone, Copy)]
enum Signed {
    Correctly,
    Wrongly,
    Not,
}

fn signature(secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// The production router serving `watches` on an already-bound local port.
struct Receiver {
    url: String,
    client: reqwest::Client,
}

impl Receiver {
    async fn start(env: &Env, watches: PrWatches) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let clock: Arc<dyn Clock> = env.clock.clone();
        let app = router(WebhookState {
            watches,
            clock,
            secret: SECRET.to_vec(),
            settle: Duration::seconds(15),
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url: format!("http://{addr}{WEBHOOK_PATH}"),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    /// Serving the bucket `env` polls.
    async fn on(env: &Env) -> Self {
        Self::start(env, PrWatches::new(&env.js)).await
    }

    async fn send(&self, event: Option<&str>, body: &[u8], signed: Signed) -> (StatusCode, String) {
        let mut request = self
            .client
            .post(&self.url)
            .header("x-github-delivery", "72d3162e-cc78-11e3-81ab-4c9367dc0958")
            .body(body.to_vec());
        if let Some(event) = event {
            request = request.header("x-github-event", event);
        }
        match signed {
            Signed::Correctly => {
                request = request.header("x-hub-signature-256", signature(SECRET, body))
            }
            Signed::Wrongly => {
                request = request.header("x-hub-signature-256", signature(b"not-the-secret", body))
            }
            Signed::Not => {}
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.text().await.unwrap_or_default())
    }

    async fn deliver(&self, event: &str, payload: &Value) -> (StatusCode, String) {
        self.send(
            Some(event),
            payload.to_string().as_bytes(),
            Signed::Correctly,
        )
        .await
    }
}

fn repository(repo: &str) -> Value {
    json!({ "name": repo, "owner": { "login": "o" } })
}

/// An `issue_comment` delivery on pull request `o/<repo>#7`.
fn comment_on(repo: &str) -> Value {
    json!({
        "action": "created",
        "issue": { "number": 7, "pull_request": { "url": "https://api.github.com/x" } },
        "repository": repository(repo),
    })
}

fn ping() -> Value {
    json!({ "zen": "Keep it logically awesome.", "hook_id": 1 })
}

/// A body counted as `matched`/`marked`.
fn counts(body: &str) -> (u64, u64) {
    let value: Value = serde_json::from_str(body).unwrap();
    (
        value["matched"].as_u64().unwrap(),
        value["marked"].as_u64().unwrap(),
    )
}

/// An environment with open pull requests `o/r#7` and `o/s#7`.
async fn two_repositories() -> Env {
    let mut world = world_with(Pr::open("o", "r"));
    world.prs.insert("o/s".into(), Pr::open("o", "s"));
    world.installations.insert("o/s".into(), 42);
    Env::with_mock(Mock::start(world).await).await
}

async fn watch(env: &Env, session: &Session, pr_url: &str) -> String {
    let watched = env
        .call(session, "watch_pull_request", json!({ "pr_url": pr_url }))
        .await
        .unwrap();
    assert_eq!(watched["status"], "watching", "{watched}");
    let stored = env.stored().await;
    stored
        .into_iter()
        .find(|stored| stored.watch.storage_key == session.storage_key)
        .unwrap()
        .watch
        .key()
}

/// A watch handle whose JetStream API prefix nothing answers, so every read fails.
async fn unreachable(env: &Env) -> PrWatches {
    let broken = PrWatches::new(&jetstream::with_prefix(env.client.clone(), "$NOBODY.API"));
    assert!(broken.list_all().await.is_err(), "the fault is real");
    broken
}

async fn wake_by_key(env: &Env) -> Vec<(String, PollOutcome)> {
    env.poller.wake().await.unwrap()
}

fn outcome_of(outcomes: &[(String, PollOutcome)], key: &str) -> PollOutcome {
    outcomes
        .iter()
        .find(|(candidate, _)| candidate == key)
        .unwrap_or_else(|| panic!("no outcome for {key}: {outcomes:?}"))
        .1
}

async fn revision_of(env: &Env, key: &str) -> u64 {
    env.stored()
        .await
        .into_iter()
        .find(|stored| stored.watch.key() == key)
        .unwrap()
        .revision
}

#[tokio::test(flavor = "multi_thread")]
async fn deliveries_coalesce_and_the_watch_polls_once_settled() {
    let env = two_repositories().await;
    let (session_n, session_m) = (env.session().await, env.session().await);
    let n = watch(&env, &session_n, PR_URL).await;
    let m = watch(&env, &session_m, OTHER_PR_URL).await;
    env.comment(9001, "new activity on N");
    let receiver = Receiver::on(&env).await;
    let before = revision_of(&env, &n).await;
    let prompts_before = env.prompts(&session_n).await.len();

    let (status, body) = receiver.deliver("issue_comment", &comment_on("r")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = revision_of(&env, &n).await;
    assert_ne!(after, before, "the first delivery marks N");
    let (status, body) = receiver.deliver("issue_comment", &comment_on("r")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        revision_of(&env, &n).await,
        after,
        "a second delivery inside the settle window leaves N alone"
    );
    assert_eq!(
        env.stored()
            .await
            .into_iter()
            .find(|stored| stored.watch.key() == n)
            .unwrap()
            .watch
            .next_poll_at,
        env.now() + Duration::seconds(15)
    );

    env.mock.clear();
    let early = wake_by_key(&env).await;
    assert_eq!(outcome_of(&early, &n), PollOutcome::NotDue);
    assert_eq!(
        revision_of(&env, &n).await,
        after,
        "the early wake wrote nothing"
    );
    assert!(
        !env.mock
            .hits()
            .iter()
            .any(|hit| hit.route().starts_with("repos/o/r/")),
        "nothing fetched N before the settle delay: {:?}",
        env.mock.hits()
    );

    env.advance(Duration::seconds(15));
    let settled = wake_by_key(&env).await;
    assert_eq!(outcome_of(&settled, &n), PollOutcome::Delivered);
    assert_eq!(outcome_of(&settled, &m), PollOutcome::NotDue);
    assert_eq!(env.prompts(&session_n).await.len(), prompts_before + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_opened_pull_request_binds_a_waiting_branch_watch_on_the_next_wake() {
    let env = Env::start().await;
    let session = env.session().await;
    env.wait_for_branch(&session, Some("main")).await;
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    env.open_pull(7, "main");
    let receiver = Receiver::on(&env).await;

    let opened = json!({
        "action": "opened",
        "number": 7,
        "repository": repository("r"),
        "pull_request": {
            "number": 7,
            "head": { "ref": super::super::BRANCH, "repo": { "owner": { "login": "o" } } },
            "base": { "ref": "main" },
        },
    });
    let (status, body) = receiver.deliver("pull_request", &opened).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(counts(&body), (1, 1));

    env.advance(Duration::seconds(15));
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    assert_eq!(env.only().await.watch.number, Some(7));
}

#[tokio::test(flavor = "multi_thread")]
async fn signatures_are_checked_before_the_bucket_is_read() {
    let env = Env::start().await;
    let receiver = Receiver::start(&env, unreachable(&env).await).await;
    let body = comment_on("r").to_string();

    let (status, _) = receiver
        .send(Some("issue_comment"), body.as_bytes(), Signed::Correctly)
        .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a signed delivery reaches the bucket"
    );
    for signed in [Signed::Not, Signed::Wrongly] {
        let (status, _) = receiver
            .send(Some("issue_comment"), body.as_bytes(), signed)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_without_an_event_header_is_a_bad_request() {
    let env = Env::start().await;
    // Unreachable, so reading the bucket first would answer 503.
    let receiver = Receiver::start(&env, unreachable(&env).await).await;
    let body = comment_on("r").to_string();
    let (status, _) = receiver
        .send(None, body.as_bytes(), Signed::Correctly)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_payload_for_a_handled_event_is_a_bad_request() {
    let env = Env::start().await;
    // Unreachable, so reading the bucket first would answer 503.
    let receiver = Receiver::start(&env, unreachable(&env).await).await;
    for body in [&b"not json"[..], br#"{"action":"created"}"#] {
        let (status, _) = receiver
            .send(Some("issue_comment"), body, Signed::Correctly)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ping_is_acknowledged_and_marks_nothing() {
    let env = Env::start().await;
    let receiver = Receiver::on(&env).await;
    let (status, body) = receiver.deliver("ping", &ping()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(counts(&body), (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn bodies_up_to_the_limit_are_accepted_and_larger_ones_refused() {
    let env = Env::start().await;
    let receiver = Receiver::on(&env).await;
    let padded = |bytes: usize| {
        let mut payload = ping();
        payload["padding"] = Value::String("x".repeat(bytes));
        payload.to_string().into_bytes()
    };

    let (status, body) = receiver
        .send(Some("ping"), &padded(3 * 1024 * 1024), Signed::Correctly)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = receiver
        .send(Some("ping"), &padded(MAX_BODY_BYTES + 1), Signed::Correctly)
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_watch_bucket_is_service_unavailable() {
    let env = Env::start().await;
    let receiver = Receiver::start(&env, unreachable(&env).await).await;
    let (status, body) = receiver.deliver("issue_comment", &comment_on("r")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_watch_bucket_holds_no_watches_to_mark() {
    let env = Env::start().await;
    env.js.delete_key_value(PR_WATCHES_BUCKET).await.unwrap();
    let receiver = Receiver::on(&env).await;
    let (status, body) = receiver.deliver("issue_comment", &comment_on("r")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(counts(&body), (0, 0));
}
