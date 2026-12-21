// SPDX-License-Identifier: MIT OR Apache-2.0

//! When watches end: gone or recreated sessions, expiry, closed pull requests, and
//! the failures that don't end them.

use super::{admission, message, Env, Session, HEAD, PR_URL};
use crate::{
    fetch::world_with,
    mock::{reply, Pr},
};
use axum::http::StatusCode;
use chrono::Duration;
use harnx_github_pr_tools::poller::PollOutcome;
use serde_json::json;
use std::sync::{
    atomic::{AtomicU16, Ordering},
    Arc,
};

fn due() -> Duration {
    Duration::minutes(16)
}

#[tokio::test]
async fn a_deleted_session_loses_its_watch_without_a_prompt_or_a_fetch() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.comment(1, "news");
    env.purge(&session).await;
    env.advance(due());
    env.mock.clear();
    assert_eq!(env.wake().await, [PollOutcome::SessionGone]);
    assert!(env.stored().await.is_empty());
    assert!(env.mock.hits().is_empty());
    assert!(env.prompts(&session).await.is_empty());
}

#[tokio::test]
async fn a_session_recreated_under_the_same_id_loses_the_old_watch() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.comment(1, "news");
    env.recreate(&session).await;

    // The new incarnation neither sees nor removes the old record.
    let listed = env
        .call(&session, "list_pull_request_watches", json!({}))
        .await
        .unwrap();
    assert_eq!(listed["watches"], json!([]));
    let refused = env
        .call(
            &session,
            "unwatch_pull_request",
            json!({ "pr_url": PR_URL }),
        )
        .await;
    assert!(message(refused).starts_with("not_watching:"));
    assert_eq!(env.stored().await.len(), 1);

    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::SessionGone]);
    assert!(env.stored().await.is_empty());
    assert!(env.prompts(&session).await.is_empty());
}

#[tokio::test]
async fn a_recreated_session_that_registers_again_never_gets_the_old_batch() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let old = env.stage("old batch", env.now() + due()).await.watch;
    env.recreate(&session).await;
    assert_eq!(env.watch(&session).await["status"], "watching");
    let new = env.only().await.watch;
    assert_ne!(new.generation, old.generation);
    assert!(new.pending.is_none());

    env.comment(1, "news");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let prompts = env.prompts(&session).await;
    assert!(prompts.iter().all(|(id, _)| *id != admission(&old, 0)));
    assert!(prompts.iter().all(|(_, text)| text != "old batch"));
    assert_eq!(prompts.last().unwrap().0, admission(&new, 0));
}

#[tokio::test]
async fn a_watch_expires_three_days_after_its_last_registration() {
    let env = Env::start().await;
    let session = env.session().await;
    let registered = env.now();
    let reply = env.watch(&session).await;
    let expires_at = env.only().await.watch.expires_at;
    assert_eq!(expires_at, registered + Duration::days(3));
    assert_eq!(reply["expires_at"], json!(expires_at));

    env.advance(Duration::days(2));
    env.watch(&session).await;
    let renewed = env.only().await.watch.expires_at;
    assert_eq!(renewed, env.now() + Duration::days(3));

    env.advance(Duration::days(3) - Duration::minutes(1));
    assert_ne!(env.wake().await, [PollOutcome::Expired]);
    env.advance(Duration::minutes(2));
    assert_eq!(env.wake().await, [PollOutcome::Expired]);
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn a_merged_pull_request_gets_one_final_batch_then_the_watch_ends() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    {
        let mut world = env.mock.world();
        let pr = world.prs.get_mut("o/r").unwrap();
        pr.pull["state"] = json!("closed");
        pr.pull["merged"] = json!(true);
        pr.pull["updated_at"] = json!("2026-01-02T00:00:00Z");
    }
    env.comment(1, "shipped");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Ended]);
    assert!(env.stored().await.is_empty());
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].1.contains("shipped"), "{}", prompts[0].1);
    env.advance(due());
    assert!(env.wake().await.is_empty());
    assert_eq!(env.prompts(&session).await.len(), 1);
}

#[tokio::test]
async fn a_pull_request_closed_unmerged_reports_the_closure_then_the_watch_ends() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    {
        let mut world = env.mock.world();
        let pr = world.prs.get_mut("o/r").unwrap();
        pr.pull["state"] = json!("closed");
        pr.pull["updated_at"] = json!("2026-01-02T00:00:00Z");
    }
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Ended]);
    assert!(env.stored().await.is_empty());
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(
        prompts[0].1.to_lowercase().contains("closed"),
        "{}",
        prompts[0].1
    );
    assert!(
        !prompts[0].1.to_lowercase().contains("merged"),
        "{}",
        prompts[0].1
    );
}

#[tokio::test]
async fn failed_fetches_keep_the_watch_and_its_cursors() {
    let status = Arc::new(AtomicU16::new(0));
    let failing = status.clone();
    let env = Env::with_hook(world_with(Pr::open("o", "r")), move |hit| {
        let status = failing.load(Ordering::SeqCst);
        (status != 0 && hit.route() == "repos/o/r/pulls/7").then(|| {
            let code = StatusCode::from_u16(status).unwrap();
            let headers: &[(&str, &str)] = if status == 429 {
                &[("retry-after", "1800")]
            } else {
                &[]
            };
            reply(code, headers, "{}")
        })
    })
    .await;
    let session = env.session().await;
    env.watch(&session).await;
    let before = env.only().await.watch;
    for (code, error) in [
        (500, "GitHub request failed"),
        (404, "not accessible"),
        (429, "rate limited"),
    ] {
        status.store(code, Ordering::SeqCst);
        env.advance(Duration::hours(1));
        assert_eq!(env.wake().await, [PollOutcome::FetchFailed], "{code}");
        let watch = env.only().await.watch;
        assert_eq!(watch.cursors, before.cursors, "{code}");
        assert_eq!(watch.generation, before.generation);
        let last_error = watch.last_error.unwrap_or_default();
        assert!(last_error.contains(error), "{code}: {last_error}");
        let retry = if code == 429 {
            env.now() + Duration::minutes(30)
        } else {
            env.now() + env.settings.active
        };
        assert_eq!(watch.next_poll_at, retry, "{code}");
    }
    status.store(0, Ordering::SeqCst);
    env.advance(Duration::hours(1));
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    assert!(env.only().await.watch.last_error.is_none());
}

// Branch watches waiting for their pull request.

/// What every closing notice ends with.
const STOPPED: &str = "This watch has stopped. Register a new watch if you push this branch \
     again for a new pull request.";

/// Marks the mock's PR #7 closed, merged or not.
fn close(env: &Env, merged: bool) {
    let mut world = env.mock.world();
    let pr = world.prs.get_mut("o/r").unwrap();
    pr.pull["state"] = json!("closed");
    pr.pull["merged"] = json!(merged);
    pr.pull["updated_at"] = json!("2026-01-02T00:00:00Z");
}

/// A session with a branch watch that already delivered PR #7's opening.
async fn opened(env: &Env) -> Session {
    let session = env.session().await;
    env.wait_for_branch(&session, None).await;
    env.open_pull(7, "main");
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    session
}

#[tokio::test]
async fn a_waiting_watch_polls_at_the_active_interval_and_never_goes_idle() {
    let env = Env::start().await;
    let session = env.session().await;
    env.wait_for_branch(&session, None).await;
    let mut waited = Duration::zero();
    while waited <= env.settings.idle_after * 2 {
        assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
        let watch = env.only().await.watch;
        assert!(watch.is_waiting());
        assert_eq!(watch.next_poll_at, env.now() + env.settings.active);
        env.advance(env.settings.active);
        waited += env.settings.active;
    }
    assert!(env.prompts(&session).await.is_empty());
}

#[tokio::test]
async fn a_bound_branch_watch_stops_with_guidance_when_its_pull_request_merges() {
    let env = Env::start().await;
    let session = opened(&env).await;
    close(&env, true);
    env.comment(1, "shipped");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Ended]);
    assert!(env.stored().await.is_empty());
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    let last = &prompts[1].1;
    assert!(last.contains("shipped"), "{last}");
    assert!(
        last.ends_with(&format!("o/r#7 was merged. {STOPPED}")),
        "{last}"
    );
}

#[tokio::test]
async fn a_bound_branch_watch_stops_with_guidance_when_its_pull_request_closes() {
    let env = Env::start().await;
    let session = opened(&env).await;
    close(&env, false);
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Ended]);
    assert!(env.stored().await.is_empty());
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    let last = &prompts[1].1;
    assert!(
        last.ends_with(&format!("o/r#7 was closed without merging. {STOPPED}")),
        "{last}"
    );
}

#[tokio::test]
async fn a_pull_request_already_closed_when_found_gets_one_opened_and_closed_message() {
    let env = Env::start().await;
    let session = env.session().await;
    let waiting = env.wait_for_branch(&session, None).await;
    // Listed as open, closed by the time its snapshot is read.
    env.open_pull(7, "main");
    close(&env, false);
    assert_eq!(env.wake().await, [PollOutcome::Ended]);
    assert!(env.stored().await.is_empty());
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(prompts[0].0, admission(&waiting.watch, 0));
    let text = &prompts[0].1;
    assert!(
        text.starts_with(&format!(
            "[GitHub PR watch] o/r#7: opened from {HEAD}, 1 event so far ({PR_URL})"
        )),
        "{text}"
    );
    assert!(
        text.ends_with(&format!("o/r#7 was closed without merging. {STOPPED}")),
        "{text}"
    );
}

#[tokio::test]
async fn several_open_pull_requests_end_a_waiting_watch_with_one_message() {
    let env = Env::start().await;
    let session = env.session().await;
    env.wait_for_branch(&session, None).await;
    env.open_pull(7, "main");
    env.open_pull(8, "release");
    assert_eq!(env.wake().await, [PollOutcome::Ended]);
    assert!(env.stored().await.is_empty());
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    let text = &prompts[0].1;
    assert!(
        text.starts_with(&format!(
            "[GitHub PR watch] o/r: 2 open pull requests from {HEAD}"
        )),
        "{text}"
    );
    for expected in [
        PR_URL,
        "https://github.com/o/r/pull/8",
        "stopped",
        "pr_url",
        "base",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    env.advance(due());
    assert!(env.wake().await.is_empty());
}

#[tokio::test]
async fn failed_lookups_and_first_reads_keep_the_watch_waiting_without_a_message() {
    let failing = Arc::new(AtomicU16::new(0));
    let route = failing.clone();
    let env = Env::with_hook(world_with(Pr::open("o", "r")), move |hit| {
        let target = match route.load(Ordering::SeqCst) {
            0 => return None,
            1 => "repos/o/r/pulls",
            _ => "repos/o/r/pulls/7",
        };
        (hit.route() == target).then(|| reply(StatusCode::INTERNAL_SERVER_ERROR, &[], "{}"))
    })
    .await;
    let session = env.session().await;
    env.wait_for_branch(&session, None).await;
    env.open_pull(7, "main");
    for step in [1, 2] {
        failing.store(step, Ordering::SeqCst);
        assert_eq!(env.wake().await, [PollOutcome::FetchFailed], "{step}");
        let watch = env.only().await.watch;
        assert!(watch.is_waiting(), "{step}");
        let last_error = watch.last_error.unwrap_or_default();
        assert!(
            last_error.contains("GitHub request failed"),
            "{step}: {last_error}"
        );
        assert_eq!(watch.next_poll_at, env.now() + env.settings.active);
        assert!(env.prompts(&session).await.is_empty(), "{step}");
        env.advance(env.settings.active);
    }
    failing.store(0, Ordering::SeqCst);
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let watch = env.only().await.watch;
    assert!(watch.last_error.is_none());
    assert_eq!(env.prompts(&session).await.len(), 1);
}

#[tokio::test]
async fn an_expired_waiting_watch_is_removed_without_a_message() {
    let env = Env::start().await;
    let session = env.session().await;
    env.wait_for_branch(&session, None).await;
    env.open_pull(7, "main");
    env.advance(env.settings.ttl);
    env.mock.clear();
    assert_eq!(env.wake().await, [PollOutcome::Expired]);
    assert!(env.stored().await.is_empty());
    assert!(env.lookups().is_empty());
    assert!(env.prompts(&session).await.is_empty());
}

#[tokio::test]
async fn a_branch_registered_before_its_pull_request_follows_it_to_the_merge() {
    let env = Env::start().await;
    let session = env.session().await;
    let waiting = env
        .call(
            &session,
            "watch_pull_request",
            json!({ "repo": "o/r", "branch": super::BRANCH }),
        )
        .await
        .unwrap();
    assert_eq!(waiting["status"], "waiting_for_pr", "{waiting}");
    env.advance(env.settings.active);
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);

    env.open_pull(7, "main");
    env.advance(env.settings.active);
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(
        prompts[0]
            .1
            .starts_with(&format!("[GitHub PR watch] o/r#7: opened from {HEAD}")),
        "{}",
        prompts[0].1
    );

    env.comment(1, "first look");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[1].1.contains("first look"), "{}", prompts[1].1);

    close(&env, true);
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Ended]);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 3, "{prompts:?}");
    assert!(
        prompts[2]
            .1
            .ends_with(&format!("o/r#7 was merged. {STOPPED}")),
        "{}",
        prompts[2].1
    );
    let listed = env
        .call(&session, "list_pull_request_watches", json!({}))
        .await
        .unwrap();
    assert_eq!(listed["watches"], json!([]));
}
