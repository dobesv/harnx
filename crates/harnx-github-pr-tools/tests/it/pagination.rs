// SPDX-License-Identifier: MIT OR Apache-2.0

//! List paging: page by page until a short page, `Link` ignored, failures transient,
//! `per_page` halved when a page is over the body cap.

use crate::{
    fetch::{complete, pr_ref, world_with, SESSION},
    mock::{comment, param, pat_backend, reply, watcher, Mock, Pr, Watcher},
};
use axum::http::StatusCode;
use harnx_github_pr_tools::watch::{diff, Cursors, Event, FetchOutcome, Snapshot, Tick};

const COMMENTS: &str = "repos/o/r/issues/7/comments";

fn with_comments(count: u64, body: &str) -> Pr {
    let mut pr = Pr::open("o", "r");
    for id in 1..=count {
        pr.push("issue-comments", comment(id, body));
    }
    pr
}

fn comment_pages(mock: &Mock) -> Vec<(usize, usize, bool)> {
    mock.hits()
        .iter()
        .filter(|h| h.route() == COMMENTS)
        .map(|h| {
            (
                param(h, "per_page").unwrap_or(0),
                param(h, "page").unwrap_or(0),
                h.headers.contains_key("if-none-match"),
            )
        })
        .collect()
}

#[tokio::test]
async fn full_page_reads_the_next_and_page_one_304_still_finds_page_two() {
    let mock = Mock::start(world_with(with_comments(100, "x"))).await;
    let watcher = watcher(&mock, pat_backend());
    let first = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert_eq!(first.issue_comments.as_ref().map(Vec::len), Some(100));
    // The full page 1 triggers page 2 (empty); the foreign `Link` is never followed.
    assert_eq!(comment_pages(&mock), [(100, 1, false), (100, 2, false)]);
    assert!(mock.hits().iter().all(|h| !h.path.contains("next")));
    let cursors = diff(&first, &Cursors::default(), SESSION).cursors;

    mock.world()
        .prs
        .get_mut("o/r")
        .unwrap()
        .push("issue-comments", comment(101, "on page two"));
    mock.clear();
    let second = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert_eq!(comment_pages(&mock), [(100, 1, true), (100, 2, true)]);
    let result = diff(&second, &cursors, SESSION);
    assert!(matches!(
        &result.events[..],
        [Event::Comment { id: 101, .. }]
    ));
}

async fn outcome_with(
    hook: impl Fn(usize) -> Option<axum::response::Response> + Send + Sync + 'static,
) -> FetchOutcome {
    let mock = Mock::with_hook(world_with(with_comments(100, "x")), move |hit| {
        (hit.route() == COMMENTS)
            .then(|| hook(param(hit, "page").unwrap_or(1)))
            .flatten()
    })
    .await;
    let watcher = watcher(&mock, pat_backend());
    watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await
}

#[tokio::test]
async fn redirect_later_page_failure_and_malformed_body_are_transient() {
    let redirect = outcome_with(|_| {
        Some(reply(
            StatusCode::FOUND,
            &[("location", "/api/v3/elsewhere")],
            "",
        ))
    })
    .await;
    let later =
        outcome_with(|page| (page == 2).then(|| reply(StatusCode::SERVICE_UNAVAILABLE, &[], "{}")))
            .await;
    let malformed = outcome_with(|_| {
        Some(reply(
            StatusCode::OK,
            &[("content-type", "application/json")],
            "{\"not\": \"a list\"}",
        ))
    })
    .await;
    for outcome in [redirect, later, malformed] {
        assert!(matches!(outcome, FetchOutcome::Transient(_)), "{outcome:?}");
    }
}

/// Fetches a PR with 100 issue comments of `kib` KiB each.
async fn fetch_big_comments(kib: usize) -> (Mock, Watcher, Snapshot) {
    let mock = Mock::start(world_with(with_comments(100, &"x".repeat(kib * 1024)))).await;
    let watcher = watcher(&mock, pat_backend());
    let snapshot = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    (mock, watcher, snapshot)
}

#[tokio::test]
async fn pages_between_one_and_eight_mib_are_accepted() {
    // 100 comments of 20 KiB: a 2 MiB page, over harnx-github's 1 MiB default cap.
    let (mock, _, snapshot) = fetch_big_comments(20).await;
    assert_eq!(snapshot.issue_comments.map(|c| c.len()), Some(100));
    assert_eq!(comment_pages(&mock)[0], (100, 1, false));
}

#[tokio::test]
async fn an_oversized_page_restarts_the_list_at_half_size() {
    // 100 comments of 100 KiB: a 10 MiB page at 100, 5 MiB at 50.
    let (mock, watcher, snapshot) = fetch_big_comments(100).await;
    let ids: Vec<u64> = snapshot
        .issue_comments
        .unwrap_or_default()
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, (1..=100).collect::<Vec<_>>());
    assert_eq!(
        comment_pages(&mock),
        [
            (100, 1, false),
            (50, 1, false),
            (50, 2, false),
            (50, 3, false)
        ]
    );
    // The smaller size is remembered for the next poll.
    mock.clear();
    complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert!(comment_pages(&mock).iter().all(|(size, _, _)| *size == 50));
}

#[tokio::test]
async fn only_a_ten_item_page_over_the_cap_is_transient() {
    // 1 MiB comments: even 10 per page is 10 MiB.
    let mock = Mock::start(world_with(with_comments(10, &"c".repeat(1024 * 1024)))).await;
    let watcher = watcher(&mock, pat_backend());
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(matches!(outcome, FetchOutcome::Transient(_)), "{outcome:?}");
    let sizes: Vec<usize> = comment_pages(&mock)
        .iter()
        .map(|(size, _, _)| *size)
        .collect();
    assert_eq!(sizes, [100, 50, 25, 10]);
}
