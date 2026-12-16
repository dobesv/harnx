// SPDX-License-Identifier: MIT OR Apache-2.0

//! `server::build_with`: credential selection decides whether the tools reach GitHub
//! and whether the poller joins the election.

use super::{call, message, Env, PR_URL};
use crate::mock::PREFIX;
use harnx_github_pr_tools::{
    poller::leader::{LEASE_ID, LEASE_SCOPE},
    server::{build_with, ServerOptions, Startup},
    tools::GithubPrTools,
};
use harnx_runtime::nats_lease::{ensure_lease_bucket, NatsLeaseConfig};
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn options(env: &Env) -> ServerOptions {
    ServerOptions {
        session_cluster: None,
        api_url: Some(format!("{}{PREFIX}", env.mock.origin)),
        web_url: None,
    }
}

fn build(
    env: &Env,
    vars: &[(&str, &str)],
    shutdown: &CancellationToken,
) -> anyhow::Result<GithubPrTools> {
    let lookup = |name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    };
    build_with(
        env.client.clone(),
        options(env),
        Startup {
            env: &lookup,
            gh_cli: &|| None,
            shutdown: shutdown.clone(),
        },
    )
}

/// Whether anyone holds the production poller lease.
async fn poller_lease_held(env: &Env) -> bool {
    let config = NatsLeaseConfig::default();
    let bucket = ensure_lease_bucket(&env.js, &config).await.unwrap();
    let key = config.key_for_scope(LEASE_ID, LEASE_SCOPE).unwrap();
    bucket.get(&key).await.unwrap().is_some()
}

async fn lease_held_until(env: &Env, held: bool) {
    // Broker tests can run many times slower on a contended runner
    // (docs/development/testing.md); nextest's slow-timeout catches a real hang.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while poller_lease_held(env).await != held {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the poller lease never became held={held}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_in_the_environment_reaches_github_and_starts_the_poller() {
    let env = Env::start().await;
    let session = env.session().await;
    let shutdown = CancellationToken::new();
    let tools = build(&env, &[("GH_TOKEN", "ghp_from_env")], &shutdown).unwrap();

    let watched = call(
        &tools,
        &session,
        "watch_pull_request",
        json!({ "pr_url": PR_URL }),
    )
    .await
    .unwrap();
    assert_eq!(watched["status"], "watching", "{watched}");
    let hits = env.mock.hits();
    let authorization = hits[0].headers.get("authorization").unwrap();
    assert!(
        authorization.to_str().unwrap().ends_with("ghp_from_env"),
        "the environment's token signs requests: {authorization:?}"
    );

    lease_held_until(&env, true).await;
    shutdown.cancel();
    lease_held_until(&env, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_credentials_the_tools_say_so_and_no_poller_runs() {
    let env = Env::start().await;
    let session = env.session().await;
    let shutdown = CancellationToken::new();
    let tools = build(&env, &[], &shutdown).unwrap();

    let refused = call(
        &tools,
        &session,
        "watch_pull_request",
        json!({ "pr_url": PR_URL }),
    )
    .await;
    assert!(
        message(refused).starts_with("github_credentials_missing"),
        "the tool names the missing credentials"
    );
    assert!(env.mock.hits().is_empty());
    // A spawned poller takes the free lease within milliseconds.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!poller_lease_held(&env).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_app_installation_id_fails_startup() {
    let env = Env::start().await;
    let shutdown = CancellationToken::new();
    let vars = [
        ("GITHUB_APP_ID", "1"),
        ("GITHUB_APP_PRIVATE_KEY", "/nonexistent.pem"),
        ("GITHUB_APP_INSTALLATION_ID", "zero"),
        ("GH_TOKEN", "ghp_unused"),
    ];
    let error = build(&env, &vars, &shutdown).err().expect("startup fails");
    assert!(
        error.to_string().contains("GITHUB_APP_INSTALLATION_ID"),
        "{error:#}"
    );
}
