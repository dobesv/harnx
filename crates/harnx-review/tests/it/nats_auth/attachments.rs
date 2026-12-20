// SPDX-License-Identifier: MIT OR Apache-2.0

//! The attachment listener as the real binary starts it: OAuth mode with `--attachment-base`,
//! and the bases startup refuses.

use super::{fixture::AuthFixture, token_broker::TokenBroker};
use crate::local_mode::process;
use axum::http::StatusCode;
use harnx_review::auth::config::OAuthProvider;
use std::{net::TcpListener, path::Path, process::Stdio, time::Duration};
use tokio::process::{Child, Command};

/// A free loopback port. The caller holds the listener until just before spawning, so two
/// reservations can't get the same port. That narrows the race but doesn't close it: between
/// the drop and the child's bind, another process can still take the port. The test needs
/// the addresses before spawning (the public and attachment bases name them), so `:0` with
/// a reported address isn't an option.
fn reserve() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

/// `harnx-review` in OAuth mode against the fixture's NATS and GitHub, plus `extra` arguments,
/// with the harness environment scrub (no inherited `HARNX_REVIEW_*` or `HARNX_NATS_*`).
fn oauth_command(f: &AuthFixture, broker: &TokenBroker, config: &Path, extra: &[&str]) -> Command {
    let mut command = process::command(f.git.root.path());
    broker.authenticated_env(&mut command);
    command
        .arg("--cache-root")
        .arg(f.git.root.path().join("process-cache"))
        .arg("--github-token-file")
        .arg(f.git.root.path().join("token"))
        .arg("--auth-config")
        .arg(config)
        .args(extra);
    command
}

/// Polls `url` until it answers 200, failing early when the process exits.
async fn wait_healthy(child: &mut Child, client: &reqwest::Client, url: &str, log: &Path) {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "{}",
                tokio::fs::read_to_string(log).await.unwrap()
            );
            if client
                .get(url)
                .send()
                .await
                .is_ok_and(|r| r.status() == StatusCode::OK)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn oauth_process_serves_attachments_on_the_explicit_attachment_addr() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let broker = TokenBroker::new().await;
    let config = broker.auth_config(&f).await;
    let (review, attachments) = (reserve(), reserve());
    let (addr, attachment_addr) = (
        review.local_addr().unwrap(),
        attachments.local_addr().unwrap(),
    );
    let public_base = format!("http://{addr}/review/");
    // Another loopback host than the public base, without the trailing slash startup adds.
    let attachment_base = format!("http://localhost:{}/files", attachment_addr.port());
    let log = f.git.root.path().join("attachments.stderr");
    let mut command = oauth_command(
        &f,
        &broker,
        &config,
        &[
            "--addr",
            &addr.to_string(),
            "--public-base",
            &public_base,
            "--attachment-base",
            &attachment_base,
            "--attachment-addr",
            &attachment_addr.to_string(),
        ],
    );
    command.stderr(std::fs::File::create(&log).unwrap());
    drop((review, attachments));
    let mut child = command.spawn().unwrap();
    let client = process::client();
    wait_healthy(&mut child, &client, &format!("{public_base}healthz"), &log).await;
    let files = format!("http://{attachment_addr}/files/");
    wait_healthy(&mut child, &client, &format!("{files}healthz"), &log).await;
    let plan = "cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fp";
    let url = format!("{files}plans/{plan}/credential/media/pantheon%2Fdaedalus/ayLHiQ/abc");
    // OAuth mode has no local `Host` check: any authority the ingress forwards reaches the
    // handler, which answers an unlinked plan with the uniform 404.
    let response = client
        .get(&url)
        .header("host", "attachments.review.example")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["error"],
        "not_found"
    );
    // Under the normalized `/files/` prefix the path is an attachment URL: writes get 405.
    let response = client.post(&url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    let stderr = tokio::fs::read_to_string(&log).await.unwrap();
    assert!(
        stderr.contains(&format!(
            "harnx-review plan attachments listening on {attachment_addr}"
        )),
        "{stderr}"
    );
    assert!(
        !stderr.contains("plan attachments are disabled"),
        "{stderr}"
    );
    broker.assert_sanitized(&stderr);
}

#[tokio::test]
async fn oauth_process_refuses_an_attachment_base_on_the_public_host() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let broker = TokenBroker::new().await;
    let config = broker.auth_config(&f).await;
    let output = oauth_command(
        &f,
        &broker,
        &config,
        &[
            "--addr",
            "127.0.0.1:0",
            "--public-base",
            "http://127.0.0.1/review/",
            // Same host, another port and path: still the review UI's site. Startup refuses
            // before binding anything, so the ports never need to be free.
            "--attachment-base",
            "http://127.0.0.1:8087/files/",
            "--attachment-addr",
            "127.0.0.1:8087",
        ],
    )
    .stderr(Stdio::piped())
    .output();
    let output = tokio::time::timeout(Duration::from_secs(15), output)
        .await
        .expect("a refused attachment base must end startup within 15 seconds")
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("attachment base must use a host other than the public base's"),
        "{stderr}"
    );
    assert!(!stderr.contains("plan attachments listening"), "{stderr}");
}

#[tokio::test]
async fn local_process_refuses_an_attachment_base() {
    let root = tempfile::tempdir().unwrap();
    let output = process::command(root.path())
        .env(
            "HARNX_REVIEW_ATTACHMENT_BASE",
            "https://attachments.example/",
        )
        .arg("--cache-root")
        .arg(root.path().join("cache"))
        .stderr(Stdio::piped())
        .output();
    let output = tokio::time::timeout(Duration::from_secs(15), output)
        .await
        .expect("local mode must refuse --attachment-base within 15 seconds")
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("local mode (no --auth-config) serves plan attachments from a second loopback port; remove --attachment-base"),
        "{stderr}"
    );
}
