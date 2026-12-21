// SPDX-License-Identifier: MIT OR Apache-2.0

//! The three tools against stored watches and the mock.

use super::{call, message, Env, Session, BRANCH, HEAD, PR_URL};
use crate::{
    fetch::world_with,
    mock::{query_value, reply, Pr},
};
use axum::http::StatusCode;
use harnx_github_pr_tools::tools::GithubPrTools;
use serde_json::{json, Value};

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
    assert_eq!(env.only().await.watch.number, Some(7));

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
async fn a_branch_with_several_open_pull_requests_is_an_error() {
    let env = Env::start().await;
    let session = env.session().await;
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
    assert!(several.contains("base"), "{several}");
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

// Branch targets.

fn by_branch(extra: Value) -> Value {
    let mut args = json!({ "repo": "o/r", "branch": BRANCH });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    args
}

async fn watch_branch(env: &Env, session: &Session, extra: Value) -> Value {
    env.call(session, WATCH, by_branch(extra)).await.unwrap()
}

#[tokio::test]
async fn a_branch_without_a_pull_request_waits_for_one() {
    let env = Env::start().await;
    let session = env.session().await;
    let waiting = watch_branch(&env, &session, json!({})).await;
    assert_eq!(waiting["status"], "waiting_for_pr", "{waiting}");
    assert_eq!(waiting["state"], "waiting_for_pr", "{waiting}");
    assert_eq!(waiting["pull_request"], Value::Null, "{waiting}");
    assert_eq!(waiting["pr_url"], Value::Null, "{waiting}");
    assert_eq!(waiting["branch"], BRANCH, "{waiting}");
    assert_eq!(waiting["head_owner"], "o", "{waiting}");
    // The registration just looked, so the poller looks next an active interval later.
    let watch = env.only().await.watch;
    assert!(watch.is_waiting());
    assert_eq!(watch.next_poll_at, env.now() + env.settings.active);

    let listed = env.call(&session, LIST, json!({})).await.unwrap();
    let entry = &listed["watches"][0];
    assert_eq!(entry["status"], "waiting_for_pr", "{listed}");
    assert_eq!(entry["pull_request"], Value::Null, "{listed}");
    assert_eq!(entry["pr_url"], Value::Null, "{listed}");
    assert_eq!(entry["branch"], BRANCH, "{listed}");
    assert_eq!(entry["head_owner"], "o", "{listed}");
    assert_eq!(entry["base"], Value::Null, "{listed}");
}

#[tokio::test]
async fn a_misspelled_repository_fails_at_registration() {
    let env = Env::start().await;
    let session = env.session().await;
    let refused = message(
        env.call(
            &session,
            WATCH,
            json!({ "repo": "o/typo", "branch": BRANCH }),
        )
        .await,
    );
    assert!(refused.starts_with("pr_not_accessible:"), "{refused}");
    assert!(refused.contains("o/typo"), "{refused}");
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn a_branch_with_one_open_pull_request_is_watched_at_once() {
    let env = Env::start().await;
    let session = env.session().await;
    env.open_pull(7, "main");
    env.mock
        .world()
        .prs
        .get_mut("o/r")
        .unwrap()
        .push(
            "statuses",
            json!({"id": 1, "context": "lint", "state": "failure", "updated_at": "2026-01-01T00:00:00Z"}),
        );
    let watched = watch_branch(&env, &session, json!({})).await;
    assert_eq!(watched["status"], "watching", "{watched}");
    assert_eq!(watched["state"], "watching", "{watched}");
    assert_eq!(watched["pull_request"], "o/r#7", "{watched}");
    assert_eq!(watched["pr_url"], PR_URL, "{watched}");
    assert_eq!(watched["branch"], BRANCH, "{watched}");
    assert!(
        watched["current_summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("lint")),
        "{watched}"
    );
    let watch = env.only().await.watch;
    assert_eq!(watch.number, Some(7));
    assert!(!watch.is_waiting());
}

#[tokio::test]
async fn a_closed_pull_request_on_the_branch_is_ignored() {
    let env = Env::start().await;
    let session = env.session().await;
    env.mock.world().open_by_head.insert(
        HEAD.into(),
        vec![json!({
            "number": 7,
            "html_url": PR_URL,
            "state": "closed",
            "base": {"ref": "main"},
        })],
    );
    let waiting = watch_branch(&env, &session, json!({})).await;
    assert_eq!(waiting["status"], "waiting_for_pr", "{waiting}");
    let lookups = env.lookups();
    assert_eq!(lookups.len(), 1);
    assert_eq!(query_value(&lookups[0], "state").as_deref(), Some("open"));
    assert_eq!(query_value(&lookups[0], "head").as_deref(), Some(HEAD));
}

#[tokio::test]
async fn a_fork_branch_is_looked_up_under_the_fork() {
    for extra in [
        json!({ "head_owner": "fork" }),
        json!({ "branch": "fork:feature-x" }),
        json!({ "branch": "fork:feature-x", "head_owner": "Fork" }),
    ] {
        let env = Env::start().await;
        let session = env.session().await;
        env.mock.world().open_by_head.insert(
            "fork:feature-x".into(),
            vec![json!({"number": 7, "html_url": PR_URL, "base": {"ref": "main"}})],
        );
        let watched = watch_branch(&env, &session, extra.clone()).await;
        assert_eq!(watched["pull_request"], "o/r#7", "{extra}: {watched}");
        assert_eq!(watched["branch"], BRANCH, "{extra}: {watched}");
        assert_eq!(
            watched["head_owner"]
                .as_str()
                .map(str::to_lowercase)
                .as_deref(),
            Some("fork"),
            "{extra}: {watched}"
        );
        let lookup = &env.lookups()[0];
        assert_eq!(
            query_value(lookup, "head")
                .map(|head| head.to_lowercase())
                .as_deref(),
            Some("fork:feature-x"),
            "{extra}"
        );
    }
}

#[tokio::test]
async fn base_picks_one_of_two_open_pull_requests_from_one_head() {
    let env = Env::start().await;
    let session = env.session().await;
    env.open_pull(7, "main");
    env.open_pull(8, "release");
    let several = message(env.call(&session, WATCH, by_branch(json!({}))).await);
    assert!(several.starts_with("several_open_prs:"), "{several}");
    assert!(env.stored().await.is_empty());

    let watched = watch_branch(&env, &session, json!({ "base": "main" })).await;
    assert_eq!(watched["pull_request"], "o/r#7", "{watched}");
    assert_eq!(watched["base"], "main", "{watched}");
    let lookup = env.lookups().pop().unwrap();
    assert_eq!(query_value(&lookup, "base").as_deref(), Some("main"));
    let watch = env.only().await.watch;
    assert_eq!(watch.number, Some(7));
    assert_eq!(watch.branch.unwrap().base.as_deref(), Some("main"));
}

#[tokio::test]
async fn re_registering_a_waiting_branch_watch_renews_it() {
    let env = Env::start().await;
    let session = env.session().await;
    watch_branch(&env, &session, json!({})).await;
    env.advance(chrono::Duration::minutes(10));
    let renewed = watch_branch(&env, &session, json!({})).await;
    assert_eq!(renewed["status"], "renewed", "{renewed}");
    assert_eq!(renewed["state"], "waiting_for_pr", "{renewed}");
    let watch = env.only().await.watch;
    assert!(watch.is_waiting());
    assert_eq!(watch.next_poll_at, env.now());
}

#[tokio::test]
async fn re_registering_a_bound_branch_watch_renews_its_pull_request() {
    let env = Env::start().await;
    let session = env.session().await;
    watch_branch(&env, &session, json!({})).await;
    env.open_pull(7, "main");
    env.advance(env.settings.active);
    assert_eq!(
        env.wake().await,
        [harnx_github_pr_tools::poller::PollOutcome::Delivered]
    );
    // A second open pull request no longer matters once the watch is bound.
    env.open_pull(8, "release");
    env.mock
        .world()
        .prs
        .get_mut("o/r")
        .unwrap()
        .push(
            "statuses",
            json!({"id": 1, "context": "lint", "state": "failure", "updated_at": "2026-01-01T00:00:00Z"}),
        );
    let renewed = watch_branch(&env, &session, json!({})).await;
    assert_eq!(renewed["status"], "renewed", "{renewed}");
    assert_eq!(renewed["state"], "watching", "{renewed}");
    assert_eq!(renewed["pull_request"], "o/r#7", "{renewed}");
    assert_eq!(renewed["pr_url"], PR_URL, "{renewed}");
    assert!(
        renewed["current_summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("lint")),
        "the renewal summarizes #7 as it is now: {renewed}"
    );
    assert_eq!(env.only().await.watch.number, Some(7));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bound_branch_watch_deleted_during_renewal_comes_back_bound() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    };
    // Once armed, the next read of #7 reports in and waits for the test.
    let armed = Arc::new(AtomicBool::new(false));
    let (paused_tx, mut paused) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let hook_armed = armed.clone();
    let env = Env::with_hook(world_with(Pr::open("o", "r")), move |hit| {
        if hit.route() == "repos/o/r/pulls/7" && hook_armed.swap(false, Ordering::SeqCst) {
            paused_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }
        None
    })
    .await;
    let session = env.session().await;
    env.open_pull(7, "main");
    watch_branch(&env, &session, json!({})).await;
    let stored = env.only().await;
    assert_eq!(stored.watch.number, Some(7));

    armed.store(true, Ordering::SeqCst);
    let unwatch_meanwhile = async {
        paused.recv().await.expect("the renewal reads #7");
        env.watches
            .delete_checked(&stored.watch, stored.revision)
            .await
            .unwrap();
        release.send(()).unwrap();
    };
    let (renewed, ()) = tokio::join!(watch_branch(&env, &session, json!({})), unwatch_meanwhile);

    assert_eq!(renewed["state"], "watching", "{renewed}");
    assert_eq!(renewed["pull_request"], "o/r#7", "{renewed}");
    assert_eq!(renewed["pr_url"], PR_URL, "{renewed}");
    let watch = env.only().await.watch;
    assert_eq!(watch.number, Some(7));
    assert_ne!(watch.generation, stored.watch.generation);
}

#[tokio::test]
async fn renewing_a_bound_branch_watch_whose_pull_request_closed_is_refused() {
    let env = Env::start().await;
    let session = env.session().await;
    env.open_pull(7, "main");
    watch_branch(&env, &session, json!({})).await;
    let before = env.only().await;
    env.mock.world().prs.get_mut("o/r").unwrap().pull["state"] = json!("closed");

    let refused = message(env.call(&session, WATCH, by_branch(json!({}))).await);
    assert!(refused.starts_with("pr_closed:"), "{refused}");
    // The watch is left for the poller, which reports the close and stops it.
    assert_eq!(env.only().await, before);
}

#[tokio::test]
async fn an_expired_branch_watch_is_looked_up_afresh() {
    let env = Env::start().await;
    let session = env.session().await;
    env.open_pull(7, "main");
    watch_branch(&env, &session, json!({})).await;
    let first = env.only().await.watch;
    assert_eq!(first.number, Some(7));
    // #7 closes and the watch expires before the poller sweeps it.
    env.mock.world().prs.get_mut("o/r").unwrap().pull["state"] = json!("closed");
    env.mock.world().open_by_head.clear();
    env.advance(env.settings.ttl + chrono::Duration::minutes(1));

    let again = watch_branch(&env, &session, json!({})).await;
    assert_eq!(again["status"], "waiting_for_pr", "{again}");
    assert_eq!(again["state"], "waiting_for_pr", "{again}");
    let watch = env.only().await.watch;
    assert!(watch.is_waiting());
    assert_ne!(watch.generation, first.generation);
    assert!(watch.expires_at > env.now());
}

#[tokio::test]
async fn a_branch_and_its_pull_request_url_share_one_watch() {
    for branch_first in [true, false] {
        let env = Env::start().await;
        let session = env.session().await;
        env.open_pull(7, "main");
        let by_url = json!({ "pr_url": PR_URL });
        let (first, second) = if branch_first {
            (by_branch(json!({})), by_url)
        } else {
            (by_url, by_branch(json!({})))
        };
        env.call(&session, WATCH, first).await.unwrap();
        let again = env.call(&session, WATCH, second).await.unwrap();
        assert_eq!(again["status"], "renewed", "{branch_first}: {again}");
        assert_eq!(again["pull_request"], "o/r#7", "{branch_first}: {again}");
        assert_eq!(env.only().await.watch.number, Some(7), "{branch_first}");
    }
}

#[tokio::test]
async fn unwatching_a_waiting_branch_needs_no_github_request() {
    let env = Env::start().await;
    let session = env.session().await;
    watch_branch(&env, &session, json!({ "base": "main" })).await;
    watch_branch(&env, &session, json!({ "base": "release" })).await;
    assert_eq!(env.stored().await.len(), 2);
    let before = env.mock.hits().len();
    let removed = env
        .call(&session, UNWATCH, by_branch(json!({})))
        .await
        .unwrap();
    assert_eq!(
        removed["removed"].as_array().map(Vec::len),
        Some(2),
        "{removed}"
    );
    assert!(removed.to_string().contains("o/r@o:feature-x"), "{removed}");
    assert!(env.stored().await.is_empty());
    assert_eq!(env.mock.hits().len(), before);
}

#[tokio::test]
async fn unwatching_a_waiting_fork_branch_needs_no_github_request() {
    let env = Env::start().await;
    let session = env.session().await;
    watch_branch(&env, &session, json!({ "head_owner": "fork" })).await;
    watch_branch(&env, &session, json!({})).await;
    assert_eq!(env.stored().await.len(), 2);
    let before = env.mock.hits().len();
    let removed = env
        .call(
            &session,
            UNWATCH,
            by_branch(json!({ "branch": "fork:feature-x" })),
        )
        .await
        .unwrap();
    assert_eq!(
        removed["removed"],
        json!(["o/r@fork:feature-x"]),
        "{removed}"
    );
    assert_eq!(env.mock.hits().len(), before);
    let left = env.only().await.watch;
    assert_eq!(left.branch.unwrap().head_owner.to_lowercase(), "o");
}

#[tokio::test]
async fn unwatching_all_refuses_a_head_owner_or_base() {
    let env = Env::start().await;
    let session = env.session().await;
    watch_branch(&env, &session, json!({})).await;
    for extra in [json!({ "head_owner": "fork" }), json!({ "base": "main" })] {
        let mut args = json!({ "all": true });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let refused = message(env.call(&session, UNWATCH, args).await);
        assert!(
            refused.starts_with("invalid_request: pass either all=true"),
            "{extra}: {refused}"
        );
    }
    assert_eq!(env.stored().await.len(), 1);
}

#[tokio::test]
async fn unwatching_a_branch_into_another_base_leaves_the_pull_request_watch() {
    let env = Env::start().await;
    let session = env.session().await;
    env.open_pull(7, "main");
    env.watch(&session).await;
    let refused = message(
        env.call(&session, UNWATCH, by_branch(json!({ "base": "release" })))
            .await,
    );
    assert!(
        refused.starts_with("no_open_pr:") || refused.starts_with("not_watching:"),
        "{refused}"
    );
    let lookup = env.lookups().pop().expect("a filtered lookup");
    assert_eq!(query_value(&lookup, "head").as_deref(), Some(HEAD));
    assert_eq!(query_value(&lookup, "base").as_deref(), Some("release"));
    assert_eq!(env.only().await.watch.number, Some(7));

    // Without the base, the lookup finds #7 and removes its watch.
    let removed = env
        .call(&session, UNWATCH, by_branch(json!({})))
        .await
        .unwrap();
    assert_eq!(removed["removed"], json!(["o/r#7"]));
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn unwatching_a_pull_request_removes_its_bound_branch_watch() {
    let env = Env::start().await;
    let session = env.session().await;
    env.open_pull(7, "main");
    watch_branch(&env, &session, json!({})).await;
    let removed = env
        .call(&session, UNWATCH, json!({ "pr_url": PR_URL }))
        .await
        .unwrap();
    assert_eq!(removed["removed"], json!(["o/r#7"]));
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn head_owner_and_base_only_go_with_a_branch() {
    let env = Env::start().await;
    let session = env.session().await;
    for tool in [WATCH, UNWATCH] {
        for args in [
            json!({ "pr_url": PR_URL, "head_owner": "fork" }),
            json!({ "repo": "o/r", "number": 7, "base": "main" }),
            json!({ "repo": "o/r", "branch": "fork:feature-x", "head_owner": "other" }),
        ] {
            let refused = message(env.call(&session, tool, args.clone()).await);
            assert!(
                refused.starts_with("invalid_request:"),
                "{tool} {args}: {refused}"
            );
        }
    }
    assert!(env.mock.hits().is_empty());
    assert!(env.stored().await.is_empty());
}

#[tokio::test]
async fn a_pull_request_closed_after_the_lookup_leaves_the_branch_waiting() {
    let env = Env::start().await;
    let session = env.session().await;
    // Listed as open, closed by the time its snapshot is read.
    env.open_pull(7, "main");
    env.mock.world().prs.get_mut("o/r").unwrap().pull["state"] = json!("closed");
    let waiting = watch_branch(&env, &session, json!({})).await;
    assert_eq!(waiting["status"], "waiting_for_pr", "{waiting}");
    assert!(env.only().await.watch.is_waiting());
}
