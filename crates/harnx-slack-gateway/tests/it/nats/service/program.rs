// SPDX-License-Identifier: MIT OR Apache-2.0

//! The program itself, as an operator runs it.

use super::{
    super::{inbox::support::until, prompt::support::Gateway},
    support::send_dm,
};
use crate::support::ConfigDir;
use std::{net::SocketAddr, process::Stdio};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
};

const PROGRAM: &str = env!("CARGO_BIN_EXE_harnx-slack-gateway");

/// An address that was free a moment ago.
async fn free_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

/// The answer to an HTTP request, with its status line. Empty when nobody listens yet.
async fn get(address: SocketAddr, path: &str) -> String {
    let mut answer = String::new();
    if let Ok(mut connection) = TcpStream::connect(address).await {
        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        connection.write_all(request.as_bytes()).await.unwrap();
        connection.read_to_string(&mut answer).await.unwrap();
    }
    answer
}

fn token_file(config: &ConfigDir, name: &str, token: &str) -> String {
    config.write(name, &format!("{token}\n"));
    config.path().join(name).display().to_string()
}

async fn terminate(mut program: Child) {
    let pid = program.id().unwrap().to_string();
    let sent = Command::new("kill").args(["-TERM", &pid]).status().await;
    assert!(sent.unwrap().success());
    let status = program.wait().await.unwrap();
    assert!(status.success(), "{status}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_program_reports_its_health_and_metrics() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let slack = &gateway.slack;
    slack.be_silent(true);
    let (health, metrics) = (free_address().await, free_address().await);
    let config = &gateway.config;
    let program = Command::new(PROGRAM)
        .args(["--cluster", "shared", "--default-agent", "helper"])
        .args(["--slack-api-url", slack.url.as_str()])
        .args(["--bot-token-file", &token_file(config, "bot", "xoxb-test")])
        .args(["--app-token-file", &token_file(config, "app", "xapp-test")])
        .args(["--healthz-addr", &health.to_string()])
        .args(["--metrics-addr", &metrics.to_string()])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let answers = async |status: &str| {
        let answer = get(health, "/healthz").await;
        answer.starts_with(&format!("HTTP/1.1 {status}"))
    };
    until("healthz says no", async || answers("503").await).await;
    until("the gateway asks for a connection", async || {
        !slack.calls("apps.connections.open").is_empty()
    })
    .await;
    assert!(answers("503").await);
    slack.be_silent(false);
    until("healthz says yes", async || answers("200").await).await;

    send_dm(slack, 1, "hello").await;
    until("the DM is counted", async || {
        let text = get(metrics, "/metrics").await;
        text.contains("harnx_slack_events_total{result=\"done\"} 1")
    })
    .await;
    terminate(program).await;
}
