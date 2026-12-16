// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rate-limit policy wired into a real client: buckets, pauses and the guard.

use crate::{
    fetch::{complete, pr_ref, world_with},
    mock::{pat_backend, reply, stalled, watcher, Mock, Pr},
};
use axum::http::StatusCode;
use chrono::Duration;
use harnx_github::Bucket;
use harnx_github_pr_tools::{
    pr_ref::PrRef,
    watch::{Clock, FetchOutcome, Tick},
};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

fn limited(seconds: &str) -> axum::response::Response {
    reply(
        StatusCode::TOO_MANY_REQUESTS,
        &[("retry-after", seconds)],
        "{}",
    )
}

#[tokio::test]
async fn lookup_rate_limit_pauses_the_app_until_resume() {
    let limiting = Arc::new(AtomicBool::new(true));
    let flag = limiting.clone();
    let mock = Mock::with_hook(world_with(Pr::open("o", "r")), move |hit| {
        (hit.route() == "repos/o/r/installation" && flag.load(Ordering::SeqCst))
            .then(|| limited("120"))
    })
    .await;
    let watcher = watcher(&mock, mock.app_backend());
    let start = watcher.clock.now();
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert_eq!(
        outcome,
        FetchOutcome::RateLimited {
            bucket: Bucket::App,
            resume_at: start + Duration::seconds(120),
        }
    );
    mock.clear();
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(
        matches!(
            outcome,
            FetchOutcome::Paused {
                bucket: Bucket::App,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(mock.hits().is_empty());
    limiting.store(false, Ordering::SeqCst);
    watcher.clock.advance(Duration::seconds(121));
    complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
}

#[tokio::test]
async fn installation_pause_does_not_delay_another_installation() {
    let mut world = world_with(Pr::open("o", "r"));
    world.prs.insert("o/s".into(), Pr::open("o", "s"));
    world.installations.insert("o/s".into(), 43);
    let mock = Mock::with_hook(world, |hit| {
        (hit.route() == "repos/o/r/pulls/7").then(|| limited("300"))
    })
    .await;
    let watcher = watcher(&mock, mock.app_backend());
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(
        matches!(
            outcome,
            FetchOutcome::RateLimited {
                bucket: Bucket::Installation(42),
                ..
            }
        ),
        "{outcome:?}"
    );
    let other = PrRef::new("o", "s", 7).unwrap();
    complete(watcher.fetcher.fetch(&Tick::default(), &other).await);
    mock.clear();
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(
        matches!(
            outcome,
            FetchOutcome::Paused {
                bucket: Bucket::Installation(42),
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(mock.hits().iter().all(|h| h.route() != "repos/o/r/pulls/7"));
}

#[tokio::test]
async fn token_refresh_keeps_the_installation_bucket_paused() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let mut world = world_with(Pr::open("o", "r"));
    // Shorter than the refresh margin: every credential use mints a new token.
    world.token_seconds = 200;
    let mock = Mock::with_hook(world, move |hit| {
        (hit.route() == "repos/o/r/pulls/7" && seen.fetch_add(1, Ordering::SeqCst) == 0)
            .then(|| limited("300"))
    })
    .await;
    let watcher = watcher(&mock, mock.app_backend());
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(
        matches!(outcome, FetchOutcome::RateLimited { .. }),
        "{outcome:?}"
    );
    mock.clear();
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(
        matches!(
            outcome,
            FetchOutcome::Paused {
                bucket: Bucket::Installation(42),
                ..
            }
        ),
        "{outcome:?}"
    );
    let routes: Vec<String> = mock.hits().iter().map(|h| h.route().to_owned()).collect();
    assert!(
        routes.iter().any(|r| r.ends_with("access_tokens")),
        "{routes:?}"
    );
    assert!(!routes.iter().any(|r| r == "repos/o/r/pulls/7"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn low_remaining_pauses_after_the_current_fetch() {
    let mut world = world_with(Pr::open("o", "r"));
    world.rate_remaining = Some(10);
    let mock = Mock::start(world).await;
    let watcher = watcher(&mock, pat_backend());
    complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert_eq!(mock.hits().len(), 6);
    mock.clear();
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(
        matches!(
            outcome,
            FetchOutcome::Paused {
                bucket: Bucket::Token,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(mock.hits().is_empty());
}

#[tokio::test]
async fn a_cancelled_fetch_does_not_hold_back_later_pauses() {
    let mut world = world_with(Pr::open("o", "r"));
    world.rate_remaining = Some(10);
    let mock = Mock::with_hook(world, |hit| hit.route().ends_with("/reviews").then(stalled)).await;
    let watcher = watcher(&mock, pat_backend());
    let (tick, pr) = (Tick::default(), pr_ref());
    let reached_reviews = async {
        while !mock
            .hits()
            .iter()
            .any(|hit| hit.route().ends_with("/reviews"))
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        outcome = watcher.fetcher.fetch(&tick, &pr) => {
            panic!("the stalled fetch finished: {outcome:?}")
        }
        () = reached_reviews => {}
    }
    // Dropping the fetch ended it, so the low-remaining pause it deferred is in force.
    mock.clear();
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(
        matches!(
            outcome,
            FetchOutcome::Paused {
                bucket: Bucket::Token,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(mock.hits().is_empty());
}
