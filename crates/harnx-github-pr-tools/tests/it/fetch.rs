// SPDX-License-Identifier: MIT OR Apache-2.0

//! Snapshot fetches against the mock: conditional requests, response sharing, closure.

use crate::mock::{comment, pat_backend, reply, watcher, Mock, Pr, World, PREFIX};
use axum::http::{Method, StatusCode};
use harnx_github_pr_tools::{
    pr_ref::PrRef,
    watch::{
        diff, render, Batch, Cursors, Event, FetchOutcome, SelfAuthor, Snapshot, Tick,
        WatchingSession,
    },
};
use serde_json::json;

pub const SESSION: WatchingSession<'static> = WatchingSession {
    session_id: "sess-1",
    storage_key: "key-1",
    author: None,
};

pub fn pr_ref() -> PrRef {
    PrRef::new("o", "r", 7).unwrap()
}

pub fn world_with(pr: Pr) -> World {
    let mut world = World::default();
    world.prs.insert("o/r".into(), pr);
    world.installations.insert("o/r".into(), 42);
    world
}

pub fn complete(outcome: FetchOutcome) -> Snapshot {
    match outcome {
        FetchOutcome::Complete(snapshot) => *snapshot,
        other => panic!("expected a complete fetch, got {other:?}"),
    }
}

const SIX: [&str; 6] = [
    "repos/o/r/pulls/7",
    "repos/o/r/commits/abc1234def5678abc1234def5678abc1234def56/check-runs",
    "repos/o/r/commits/abc1234def5678abc1234def5678abc1234def56/statuses",
    "repos/o/r/issues/7/comments",
    "repos/o/r/pulls/7/comments",
    "repos/o/r/pulls/7/reviews",
];

#[tokio::test]
async fn unchanged_pr_is_six_304s_and_a_list_only_comment_is_found() {
    let mut pr = Pr::open("o", "r");
    pr.push("issue-comments", comment(1, "first"));
    let mock = Mock::start(world_with(pr)).await;
    let watcher = watcher(&mock, pat_backend());
    let first = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    let cursors = diff(&first, &Cursors::default(), SESSION).cursors;
    let routes: Vec<String> = mock.hits().iter().map(|h| h.route().to_owned()).collect();
    assert_eq!(routes, SIX);
    let check_runs = &mock.hits()[1];
    assert!(check_runs.query.contains("filter=all"));
    assert!(check_runs.query.contains("per_page=100"));

    mock.clear();
    let second = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    let hits = mock.hits();
    assert_eq!(hits.len(), 6);
    assert!(hits.iter().all(|h| h.headers.contains_key("if-none-match")));
    let again = diff(&second, &cursors, SESSION);
    assert!(again.events.is_empty() && !again.changed);

    // A new comment changes only its list; the pull request itself still answers 304.
    mock.world()
        .prs
        .get_mut("o/r")
        .unwrap()
        .push("issue-comments", comment(2, "second"));
    mock.clear();
    let third = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    let result = diff(&third, &cursors, SESSION);
    assert!(matches!(&result.events[..], [Event::Comment { id: 2, .. }]));
}

/// The token's login is looked up once a snapshot carries a marker, and only comments
/// posted by that login count as the session's own.
#[tokio::test]
async fn a_marker_counts_only_from_the_tokens_login() {
    let marked = |id, login: &str| {
        let mut c = comment(
            id,
            "done\n<!-- coding-agent:v1 {\"session_id\":\"sess-1\"} -->",
        );
        c["user"]["login"] = json!(login);
        c
    };
    let mut pr = Pr::open("o", "r");
    pr.push("issue-comments", comment(1, "plain"));
    let mut world = world_with(pr);
    world.login = Some("Agent".into());
    let mock = Mock::start(world).await;
    let watcher = watcher(&mock, pat_backend());
    complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert!(
        watcher.fetcher.self_author().is_none(),
        "no marker, no lookup"
    );
    assert!(mock.hits().iter().all(|h| h.route() != "user"));

    {
        let mut world = mock.world();
        let pr = world.prs.get_mut("o/r").unwrap();
        pr.push("issue-comments", marked(2, "agent"));
        pr.push("issue-comments", marked(3, "collaborator"));
    }
    let snapshot = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    let author = watcher.fetcher.self_author();
    assert_eq!(author, Some(SelfAuthor::Login("Agent".into())));
    let session = WatchingSession {
        author: author.as_ref(),
        ..SESSION
    };
    let result = diff(&snapshot, &Cursors::default(), session);
    let ids: Vec<u64> = result
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Comment { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, [1, 3]);
}

/// A failed login lookup leaves the identity unknown: every marked comment is reported.
#[tokio::test]
async fn an_unreadable_login_leaves_the_identity_unknown() {
    let mut pr = Pr::open("o", "r");
    pr.push(
        "issue-comments",
        comment(1, "<!-- coding-agent:v1 {\"session_id\":\"sess-1\"} -->"),
    );
    let mock = Mock::start(world_with(pr)).await;
    let watcher = watcher(&mock, pat_backend());
    complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert!(mock.hits().iter().any(|h| h.route() == "user"));
    assert_eq!(watcher.fetcher.self_author(), None);
}

#[tokio::test]
async fn every_request_uses_the_configured_prefix_and_never_graphql() {
    let mock = Mock::start(world_with(Pr::open("o", "r"))).await;
    for backend in [pat_backend(), mock.app_backend()] {
        mock.clear();
        let watcher = watcher(&mock, backend);
        complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
        let hits = mock.hits();
        assert!(hits.iter().all(|h| h.path.starts_with(PREFIX)), "{hits:?}");
        assert!(hits.iter().all(|h| !h.path.contains("graphql")));
        assert!(hits
            .iter()
            .all(|h| h.method == Method::GET || h.route().ends_with("/access_tokens")));
    }
    let routes: Vec<String> = mock.hits().iter().map(|h| h.route().to_owned()).collect();
    assert!(routes.contains(&"repos/o/r/installation".to_owned()));
    assert!(routes.contains(&"app/installations/42/access_tokens".to_owned()));
}

#[tokio::test]
async fn due_watches_on_one_pr_share_one_request_per_url() {
    let mock = Mock::start(world_with(Pr::open("o", "r"))).await;
    let watcher = watcher(&mock, pat_backend());
    let tick = Tick::default();
    let a = complete(watcher.fetcher.fetch(&tick, &pr_ref()).await);
    let b = complete(watcher.fetcher.fetch(&tick, &pr_ref()).await);
    assert_eq!(a, b);
    assert_eq!(mock.hits().len(), 6);
}

#[tokio::test]
async fn closure_with_a_failing_list_ends_with_the_incomplete_notice() {
    let mut pr = Pr::open("o", "r");
    pr.pull["state"] = json!("closed");
    pr.pull["merged"] = json!(true);
    pr.push("issue-comments", comment(3, "merging now"));
    let mock = Mock::with_hook(world_with(pr), |hit| {
        hit.route()
            .ends_with("/reviews")
            .then(|| reply(StatusCode::NOT_FOUND, &[], "{}"))
    })
    .await;
    let watcher = watcher(&mock, pat_backend());
    let snapshot = complete(watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await);
    assert!(snapshot.reviews.is_none() && !snapshot.is_complete());
    let result = diff(&snapshot, &Cursors::default(), SESSION);
    assert!(result.terminal && result.incomplete);
    let text = render(Batch {
        label: "o/r#7",
        pr_url: &snapshot.pull.html_url,
        events: &result.events,
        incomplete: result.incomplete,
        opened: None,
    });
    assert!(text
        .contains("Some final activity could not be loaded; see https://github.com/o/r/pull/7."));
    assert!(text.ends_with("o/r#7 was merged. This watch has stopped. Register a new watch if you push this branch again for a new pull request."));
}

/// A list that fails the same way on every retry (another 4xx, a body that doesn't
/// decode) can't hold up a closed pull request's final notice; an open one retries.
#[tokio::test]
async fn closure_with_a_permanent_list_failure_settles_incomplete() {
    for (status, body) in [
        (StatusCode::UNPROCESSABLE_ENTITY, "{}"),
        (StatusCode::OK, "{\"not\": \"a list\"}"),
    ] {
        let failing = move |hit: &crate::mock::Hit| {
            hit.route()
                .ends_with("/reviews")
                .then(|| reply(status, &[("content-type", "application/json")], body))
        };
        let mut pr = Pr::open("o", "r");
        pr.pull["state"] = json!("closed");
        let mock = Mock::with_hook(world_with(pr), failing).await;
        let closed = watcher(&mock, pat_backend());
        let snapshot = complete(closed.fetcher.fetch(&Tick::default(), &pr_ref()).await);
        assert!(snapshot.reviews.is_none(), "{status}");
        assert!(diff(&snapshot, &Cursors::default(), SESSION).incomplete);

        let mock = Mock::with_hook(world_with(Pr::open("o", "r")), failing).await;
        let open = watcher(&mock, pat_backend());
        let outcome = open.fetcher.fetch(&Tick::default(), &pr_ref()).await;
        assert!(
            matches!(outcome, FetchOutcome::Transient(_)),
            "{status}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn closure_with_a_retryable_list_failure_keeps_the_watch() {
    let mut pr = Pr::open("o", "r");
    pr.pull["state"] = json!("closed");
    let mock = Mock::with_hook(world_with(pr), |hit| {
        hit.route()
            .ends_with("/reviews")
            .then(|| reply(StatusCode::BAD_GATEWAY, &[], "{}"))
    })
    .await;
    let watcher = watcher(&mock, pat_backend());
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(matches!(outcome, FetchOutcome::Transient(_)), "{outcome:?}");
}

#[tokio::test]
async fn open_pr_list_failure_is_transient_and_missing_pr_not_accessible() {
    let mock = Mock::with_hook(world_with(Pr::open("o", "r")), |hit| {
        hit.route()
            .ends_with("/reviews")
            .then(|| reply(StatusCode::INTERNAL_SERVER_ERROR, &[], "{}"))
    })
    .await;
    let watcher = watcher(&mock, pat_backend());
    let outcome = watcher.fetcher.fetch(&Tick::default(), &pr_ref()).await;
    assert!(matches!(outcome, FetchOutcome::Transient(_)), "{outcome:?}");
    let missing = PrRef::new("o", "gone", 7).unwrap();
    let outcome = watcher.fetcher.fetch(&Tick::default(), &missing).await;
    assert!(
        matches!(outcome, FetchOutcome::NotAccessible(_)),
        "{outcome:?}"
    );
}
