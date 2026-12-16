// SPDX-License-Identifier: MIT OR Apache-2.0

//! The three tools against stored watches and the mock.

use super::{call, message, Env, PR_URL};
use crate::{
    fetch::world_with,
    mock::{query_value, reply, Pr},
};
use axum::http::StatusCode;
use harnx_github_pr_tools::tools::GithubPrTools;
use serde_json::json;

const WATCH: &str = "watch_pull_request";
const UNWATCH: &str = "unwatch_pull_request";
const LIST: &str = "list_pull_request_watches";

#[tokio::test]
async fn register_renew_list_and_unwatch_stay_within_the_calling_session() {
    let env = Env::start().await;
    let mine = env.session().await;
    let theirs = env.session().await;
    env.comment(1, "already here");
    let first = env.watch(&mine).await;
    assert_eq!(first["status"], "watching");
    assert_eq!(first["pull_request"], "o/r#7");
    // Only the wrapped summary carries GitHub text; no raw event array.
    assert!(first.get("current").is_none(), "{first}");
    assert_eq!(env.watch(&mine).await["status"], "renewed");
    assert_eq!(env.stored().await.len(), 1);

    let listed = env.call(&mine, LIST, json!({})).await.unwrap();
    let watches = listed["watches"].as_array().unwrap();
    assert_eq!(watches.len(), 1);
    assert_eq!(watches[0]["pull_request"], "o/r#7");
    assert_eq!(watches[0]["pr_url"], PR_URL);
    assert_eq!(
        env.call(&theirs, LIST, json!({})).await.unwrap()["watches"],
        json!([])
    );
    let refused = env
        .call(&theirs, UNWATCH, json!({ "repo": "o/r", "number": 7 }))
        .await;
    assert!(message(refused).starts_with("not_watching:"));
    assert_eq!(env.stored().await.len(), 1);

    let removed = env
        .call(&mine, UNWATCH, json!({ "repo": "O/R", "number": 7 }))
        .await
        .unwrap();
    assert_eq!(removed["removed"], json!(["o/r#7"]));
    assert!(env.stored().await.is_empty());
    let all = env
        .call(&mine, UNWATCH, json!({ "all": true }))
        .await
        .unwrap();
    assert_eq!(all["removed"], json!([]));
}

#[tokio::test]
async fn a_branch_resolves_to_its_one_open_pull_request() {
    let env = Env::start().await;
    let session = env.session().await;
    env.mock.world().open_by_head.insert(
        "o:feature".into(),
        vec![json!({"number": 7, "html_url": PR_URL})],
    );
    let watched = env
        .call(
            &session,
            WATCH,
            json!({ "repo": "o/r", "branch": "feature" }),
        )
        .await
        .unwrap();
    assert_eq!(watched["pull_request"], "o/r#7");
    let lookup = env
        .mock
        .hits()
        .into_iter()
        .find(|hit| hit.route() == "repos/o/r/pulls")
        .expect("a branch lookup");
    assert_eq!(query_value(&lookup, "head").as_deref(), Some("o:feature"));
    assert_eq!(query_value(&lookup, "state").as_deref(), Some("open"));
    assert_eq!(env.only().await.watch.number, 7);

    let removed = env
        .call(
            &session,
            UNWATCH,
            json!({ "repo": "o/r", "branch": "feature" }),
        )
        .await
        .unwrap();
    assert_eq!(removed["removed"], json!(["o/r#7"]));
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn a_rate_limited_branch_lookup_says_when_to_retry() {
    let env = Env::with_hook(world_with(Pr::open("o", "r")), |hit| {
        (hit.route() == "repos/o/r/pulls").then(|| {
            reply(
                StatusCode::TOO_MANY_REQUESTS,
                &[("retry-after", "120")],
                "{}",
            )
        })
    })
    .await;
    let session = env.session().await;
    for tool in [WATCH, UNWATCH] {
        let refused = message(
            env.call(
                &session,
                tool,
                json!({ "repo": "o/r", "branch": "feature" }),
            )
            .await,
        );
        assert!(
            refused.starts_with("rate_limited: GitHub requests are paused until "),
            "{tool}: {refused}"
        );
    }
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn a_failed_branch_lookup_says_whether_to_retry() {
    for (status, code) in [
        (StatusCode::NOT_FOUND, "pr_not_accessible:"),
        (StatusCode::UNAUTHORIZED, "pr_not_accessible:"),
        (StatusCode::FORBIDDEN, "pr_not_accessible:"),
        (StatusCode::BAD_GATEWAY, "github_unavailable:"),
    ] {
        let env = Env::with_hook(world_with(Pr::open("o", "r")), move |hit| {
            (hit.route() == "repos/o/r/pulls").then(|| reply(status, &[], "{}"))
        })
        .await;
        let session = env.session().await;
        for tool in [WATCH, UNWATCH] {
            let refused = message(
                env.call(
                    &session,
                    tool,
                    json!({ "repo": "o/r", "branch": "feature" }),
                )
                .await,
            );
            assert!(refused.starts_with(code), "{status} {tool}: {refused}");
        }
        assert!(env.stored().await.is_empty());
    }
}

#[tokio::test]
async fn a_branch_without_exactly_one_open_pull_request_is_an_error() {
    let env = Env::start().await;
    let session = env.session().await;
    let none = env
        .call(
            &session,
            WATCH,
            json!({ "repo": "o/r", "branch": "nothing" }),
        )
        .await;
    assert!(message(none).starts_with("no_open_pr:"));
    env.mock.world().open_by_head.insert(
        "o:busy".into(),
        vec![
            json!({"number": 7, "html_url": PR_URL}),
            json!({"number": 8, "html_url": "https://github.com/o/r/pull/8"}),
        ],
    );
    let several = message(
        env.call(&session, WATCH, json!({ "repo": "o/r", "branch": "busy" }))
            .await,
    );
    assert!(several.starts_with("several_open_prs:"), "{several}");
    assert!(several.contains("#8"), "{several}");
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn a_closed_pull_request_is_not_watched() {
    let env = Env::start().await;
    env.mock.world().prs.get_mut("o/r").unwrap().pull["state"] = json!("closed");
    let session = env.session().await;
    let refused = message(env.call(&session, WATCH, json!({ "pr_url": PR_URL })).await);
    assert!(refused.starts_with("pr_closed:"), "{refused}");
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn registration_without_credentials_is_refused() {
    let env = Env::start().await;
    let session = env.session().await;
    let tools = env.tools_with(None, None);
    let refused = message(call(&tools, &session, WATCH, json!({ "pr_url": PR_URL })).await);
    assert!(
        refused.starts_with("github_credentials_missing:"),
        "{refused}"
    );
    // Listing and removing need no credentials, except to look a branch up.
    assert_eq!(
        call(&tools, &session, LIST, json!({})).await.unwrap()["watches"],
        json!([])
    );
    let by_url = message(call(&tools, &session, UNWATCH, json!({ "pr_url": PR_URL })).await);
    assert!(by_url.starts_with("not_watching:"), "{by_url}");
    let by_branch = message(
        call(
            &tools,
            &session,
            UNWATCH,
            json!({ "repo": "o/r", "branch": "feature" }),
        )
        .await,
    );
    assert!(
        by_branch.starts_with("github_credentials_missing:"),
        "{by_branch}"
    );
    assert!(env.mock.hits().is_empty());
}

#[tokio::test]
async fn a_cloud_session_needs_a_session_cluster() {
    let env = Env::start().await;
    let session = env.session_leased_by("worker-a").await;
    let refused = message(env.call(&session, WATCH, json!({ "pr_url": PR_URL })).await);
    assert!(refused.starts_with("session_cluster_unset:"), "{refused}");
    assert!(refused.contains("--session-cluster"), "{refused}");
    assert!(
        refused.contains("HARNX_GITHUB_PR_SESSION_CLUSTER"),
        "{refused}"
    );
    assert!(env.stored().await.is_empty());

    let tools = env.tools_with(env.tools_access(), Some("east"));
    call(&tools, &session, WATCH, json!({ "pr_url": PR_URL }))
        .await
        .unwrap();
    assert_eq!(
        env.only().await.watch.route,
        json!({"kind": "cluster", "cluster": "east"})
    );
}

#[tokio::test]
async fn without_nats_every_call_is_refused_as_unattested() {
    let env = Env::start().await;
    let session = env.session().await;
    let refused = message(call(&GithubPrTools::new(None), &session, LIST, json!({})).await);
    assert!(refused.starts_with("session_unattested:"), "{refused}");
}
