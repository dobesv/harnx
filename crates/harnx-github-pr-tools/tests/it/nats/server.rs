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
use std::{net::SocketAddr, sync::Mutex, time::Duration};
use tokio_util::sync::CancellationToken;

fn options(env: &Env) -> ServerOptions {
    ServerOptions {
        session_cluster: None,
        api_url: Some(format!("{}{PREFIX}", env.mock.origin)),
        web_url: None,
        webhook_addr: None,
    }
}

fn build(
    env: &Env,
    vars: &[(&str, &str)],
    shutdown: &CancellationToken,
) -> anyhow::Result<GithubPrTools> {
    build_listening(env, None, vars, shutdown, &|_| {})
}

/// `build`, asking for a webhook receiver on `webhook_addr` and reporting where it bound.
fn build_listening(
    env: &Env,
    webhook_addr: Option<&str>,
    vars: &[(&str, &str)],
    shutdown: &CancellationToken,
    webhook_bound: &dyn Fn(SocketAddr),
) -> anyhow::Result<GithubPrTools> {
    let lookup = |name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    };
    build_with(
        env.client.clone(),
        ServerOptions {
            webhook_addr: webhook_addr.map(str::to_owned),
            ..options(env)
        },
        Startup {
            env: &lookup,
            gh_cli: &|| None,
            shutdown: shutdown.clone(),
            webhook_bound,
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

const SECRET: (&str, &str) = ("HARNX_GITHUB_PR_WEBHOOK_SECRET", "s3cret");
const TOKEN: (&str, &str) = ("GH_TOKEN", "ghp_x");

fn startup_error(env: &Env, addr: &str, vars: &[(&str, &str)]) -> String {
    let shutdown = CancellationToken::new();
    let error = build_listening(env, Some(addr), vars, &shutdown, &|_| {})
        .err()
        .expect("startup fails");
    shutdown.cancel();
    format!("{error:#}")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_webhook_address_without_a_secret_fails_startup() {
    let env = Env::start().await;
    let error = startup_error(&env, "127.0.0.1:0", &[TOKEN]);
    assert!(error.contains("HARNX_GITHUB_PR_WEBHOOK_SECRET"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_webhook_address_without_github_credentials_fails_startup() {
    let env = Env::start().await;
    let error = startup_error(&env, "127.0.0.1:0", &[SECRET]);
    assert!(error.contains("credentials"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_webhook_settle_fails_startup() {
    let env = Env::start().await;
    let vars = [
        SECRET,
        TOKEN,
        ("HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS", "soon"),
    ];
    let error = startup_error(&env, "127.0.0.1:0", &vars);
    assert!(
        error.contains("HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_occupied_webhook_address_fails_startup() {
    let env = Env::start().await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap().to_string();
    let error = startup_error(&env, &addr, &[SECRET, TOKEN]);
    assert!(error.contains(&addr), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_webhook_address_no_receiver_starts_and_its_settings_are_ignored() {
    let env = Env::start().await;
    let shutdown = CancellationToken::new();
    let bound = Mutex::new(None);
    let vars = [
        TOKEN,
        ("HARNX_GITHUB_PR_WEBHOOK_SECRET", ""),
        ("HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS", "soon"),
    ];
    build_listening(&env, None, &vars, &shutdown, &|addr| {
        *bound.lock().unwrap() = Some(addr)
    })
    .unwrap();
    assert_eq!(*bound.lock().unwrap(), None, "no receiver was bound");
    shutdown.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_webhook_receiver_outlives_startup_and_stops_on_shutdown() {
    let env = Env::start().await;
    let shutdown = CancellationToken::new();
    let bound = Mutex::new(None);
    build_listening(
        &env,
        Some("127.0.0.1:0"),
        &[SECRET, TOKEN],
        &shutdown,
        &|addr| *bound.lock().unwrap() = Some(addr),
    )
    .unwrap();
    let addr = bound
        .lock()
        .unwrap()
        .expect("the receiver reported its address");

    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/github/webhook"))
        .header("x-github-event", "ping")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);

    shutdown.cancel();
    // Graceful shutdown closes the listener once the server task sees the token.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while tokio::net::TcpStream::connect(addr).await.is_ok() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the receiver still accepts connections after shutdown"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
