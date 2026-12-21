// SPDX-License-Identifier: MIT OR Apache-2.0

//! Poll intervals, idle backoff and rate-limit pauses.

use super::{message, Env, PR_URL};
use crate::{
    fetch::world_with,
    mock::{reply, Pr},
};
use axum::http::StatusCode;
use chrono::Duration;
use harnx_github_pr_tools::poller::PollOutcome;
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[tokio::test]
async fn quiet_watches_back_off_after_an_hour_and_activity_or_renewal_wakes_them() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let active = env.settings.active;
    assert_eq!(env.only().await.watch.next_poll_at, env.now() + active);

    // Active polling for the first quiet hour.
    for _ in 0..3 {
        env.advance(active);
        assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
        assert_eq!(env.only().await.watch.next_poll_at, env.now() + active);
    }
    env.advance(active);
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    assert_eq!(
        env.only().await.watch.next_poll_at,
        env.now() + env.settings.idle,
        "idle after an hour without activity"
    );

    // A change found while idle switches back to the active interval.
    env.comment(1, "news");
    env.advance(env.settings.idle);
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    assert_eq!(env.only().await.watch.next_poll_at, env.now() + active);

    // Idle again, then a renewal reactivates it.
    for _ in 0..4 {
        env.advance(active);
        env.wake().await;
    }
    assert_eq!(
        env.only().await.watch.next_poll_at,
        env.now() + env.settings.idle
    );
    env.advance(Duration::minutes(5));
    env.watch(&session).await;
    let watch = env.only().await.watch;
    assert_eq!(watch.next_poll_at, env.now() + active);
    assert_eq!(watch.last_activity_at, env.now());
}

#[tokio::test]
async fn wakes_between_due_times_make_no_requests() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.mock.clear();
    for _ in 0..3 {
        env.advance(Duration::minutes(4));
        assert_eq!(env.wake().await, [PollOutcome::NotDue]);
    }
    assert!(env.mock.hits().is_empty(), "{:?}", env.mock.hits());
}

/// An environment whose repository requests answer `429` with a 10-minute
/// `retry-after` while the returned flag is set.
pub(super) async fn rate_limitable() -> (Env, Arc<AtomicBool>) {
    let limiting = Arc::new(AtomicBool::new(false));
    let flag = limiting.clone();
    let env = Env::with_hook(world_with(Pr::open("o", "r")), move |hit| {
        (flag.load(Ordering::SeqCst) && hit.route().starts_with("repos/")).then(|| {
            reply(
                StatusCode::TOO_MANY_REQUESTS,
                &[("retry-after", "600")],
                "{}",
            )
        })
    })
    .await;
    (env, limiting)
}

#[tokio::test]
async fn a_rate_limited_bucket_delays_every_watch_on_it_and_refuses_registration() {
    let (env, limiting) = rate_limitable().await;
    let first = env.session().await;
    let second = env.session().await;
    env.watch(&first).await;
    env.watch(&second).await;

    limiting.store(true, Ordering::SeqCst);
    env.advance(Duration::minutes(16));
    env.mock.clear();
    let resume = env.now() + Duration::seconds(600);
    assert_eq!(
        env.wake().await,
        [PollOutcome::FetchFailed, PollOutcome::FetchFailed]
    );
    assert_eq!(
        env.mock.hits().len(),
        1,
        "the second watch waits without a request"
    );
    for stored in env.stored().await {
        assert!(stored.watch.next_poll_at >= resume, "{:?}", stored.watch);
    }

    let third = env.session().await;
    let refused = env
        .call(&third, "watch_pull_request", json!({ "pr_url": PR_URL }))
        .await;
    let refused = message(refused);
    assert!(refused.starts_with("rate_limited:"), "{refused}");
    assert!(refused.contains(&resume.to_string()), "{refused}");
}

#[tokio::test]
async fn a_low_remaining_pause_holds_the_poller_but_not_registration() {
    let mut world = world_with(Pr::open("o", "r"));
    world.rate_remaining = Some(10);
    let env = Env::with_mock(crate::mock::Mock::start(world).await).await;
    let first = env.session().await;
    env.watch(&first).await;
    let second = env.session().await;
    assert_eq!(env.watch(&second).await["status"], "watching");

    env.advance(Duration::minutes(16));
    env.mock.clear();
    assert_eq!(
        env.wake().await,
        [PollOutcome::FetchFailed, PollOutcome::FetchFailed]
    );
    assert!(env.mock.hits().is_empty());
    for stored in env.stored().await {
        let error = stored.watch.last_error.unwrap_or_default();
        assert!(error.contains("paused"), "{error}");
    }
}
