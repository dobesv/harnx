// SPDX-License-Identifier: MIT OR Apache-2.0

//! App mode: installation binding across polls, and redirects on internal requests.

use crate::{
    fetch::{complete, pr_ref, world_with},
    mock::{reply, review_options, watcher, Mock, Pr},
};
use axum::http::StatusCode;
use harnx_github::{Github, RepoContext};
use harnx_github_pr_tools::watch::{FetchOutcome, Tick};

const LOOKUP: &str = "repos/o/r/installation";
const MINT: &str = "app/installations/42/access_tokens";

fn count(mock: &Mock, route: &str) -> usize {
    mock.hits().iter().filter(|h| h.route() == route).count()
}

#[tokio::test]
async fn registration_then_quiet_poll_skips_lookup_and_mint() {
    let mock = Mock::start(world_with(Pr::open("o", "r"))).await;
    let watcher = watcher(&mock, mock.app_backend());
    complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert_eq!((count(&mock, LOOKUP), count(&mock, MINT)), (1, 1));
    mock.clear();
    complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    let hits = mock.hits();
    assert_eq!(hits.len(), 6, "{hits:?}");
    assert!(hits.iter().all(|h| h.headers.contains_key("if-none-match")));
}

fn redirecting_lookup() -> impl Fn(&crate::mock::Hit) -> Option<axum::response::Response> {
    |hit| match hit.route() {
        LOOKUP => Some(reply(
            StatusCode::FOUND,
            &[("location", "/elsewhere/installation")],
            "",
        )),
        "/elsewhere/installation" => Some(reply(
            StatusCode::OK,
            &[("content-type", "application/json")],
            "{\"id\": 42}",
        )),
        _ => None,
    }
}

#[tokio::test]
async fn lookup_redirect_outside_the_prefix_fails_on_the_watcher_client_only() {
    let mock = Mock::with_hook(world_with(Pr::open("o", "r")), redirecting_lookup()).await;
    let watcher = watcher(&mock, mock.app_backend());
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(matches!(outcome, FetchOutcome::Transient(_)), "{outcome:?}");
    let routes: Vec<String> = mock.hits().iter().map(|h| h.route().to_owned()).collect();
    assert_eq!(routes, [LOOKUP]);

    mock.clear();
    let review = Github::new(mock.app_backend(), review_options(&mock)).unwrap();
    review
        .scoped_credential(RepoContext::ByName {
            owner: "o",
            name: "r",
        })
        .await
        .unwrap();
    let routes: Vec<String> = mock.hits().iter().map(|h| h.route().to_owned()).collect();
    assert_eq!(routes, [LOOKUP, "/elsewhere/installation", MINT]);
}
