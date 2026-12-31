// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::support::{settings, ConfigDir};
use harnx_core::abort::create_abort_signal;
use harnx_healthz::Readiness;
use harnx_runtime::{
    nats_session_metadata::SESSION_METADATA_BUCKET, nats_worker::SessionActivationRoute,
};
use harnx_slack_gateway::{harnx::Harnx, run};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// A configuration with the agent `helper`, access rules and the cluster `shared` at `url`.
fn configure(url: &str) -> ConfigDir {
    let config = ConfigDir::new();
    config.write("agents/helper.md", "Help.\n");
    config.write(
        "access.yaml",
        "rules:\n  - agents: [helper]\n    users: [U1]\n",
    );
    config.write_cluster("shared", url);
    config
}

#[tokio::test]
async fn connects_to_a_named_cluster() {
    let Some(server) = harnx_test_bins::spawn_nats_server().await.unwrap() else {
        return;
    };
    let _config = configure(server.url());

    let harnx = Harnx::connect(&settings(), create_abort_signal())
        .await
        .unwrap();
    assert_eq!(harnx.cluster, "shared");
    assert_eq!(harnx.replicas, 1);
    assert_eq!(
        harnx.route().await.unwrap(),
        SessionActivationRoute::ClusterShared
    );
    assert!(harnx.agent_exists("helper").await.unwrap());
    assert!(!harnx.agent_exists("coder").await.unwrap());
    harnx.js.query_account().await.unwrap();
}

#[tokio::test]
async fn runs_until_it_is_told_to_stop() {
    let Some(server) = harnx_test_bins::spawn_nats_server().await.unwrap() else {
        return;
    };
    let _config = configure(server.url());

    let shutdown = CancellationToken::new();
    let gateway = tokio::spawn(run(settings(), Readiness::default(), shutdown.clone()));
    wait_for_session_bucket(server.url()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!gateway.is_finished(), "stopped by itself");

    shutdown.cancel();
    gateway.await.unwrap().unwrap();
}

/// The gateway creates the bucket as the last step of connecting.
async fn wait_for_session_bucket(url: &str) {
    let js = async_nats::jetstream::new(async_nats::connect(url).await.unwrap());
    while js.get_key_value(SESSION_METADATA_BUCKET).await.is_err() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn shutdown_ends_a_start_that_is_stuck() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _config = configure(&format!("nats://{}", silent.local_addr().unwrap()));

    let shutdown = CancellationToken::new();
    let gateway = tokio::spawn(run(settings(), Readiness::default(), shutdown.clone()));
    let _connection = silent.accept().await.unwrap();
    shutdown.cancel();
    gateway.await.unwrap().unwrap();
}
