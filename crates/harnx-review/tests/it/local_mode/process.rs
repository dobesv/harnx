// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::nats_auth::fixture::AuthFixture;
use axum::http::StatusCode;
use harnx_review::auth::config::OAuthProvider;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-review"));
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|k| k.starts_with("HARNX_REVIEW_") || k.starts_with("HARNX_NATS_"))
        {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    command
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

/// Reads stderr until the line starting with `prefix` and returns the rest of that line.
async fn listening_line(child: &mut Child, prefix: &'static str) -> String {
    let stderr = child.stderr.take().unwrap();
    let mut lines = BufReader::new(stderr).lines();
    let rest = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(rest) = line.strip_prefix(prefix) {
                return rest.to_owned();
            }
        }
        panic!("process exited before listening");
    })
    .await
    .unwrap();
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    rest
}

/// Reads stderr until the local-mode listening line and returns the base URL it names.
async fn listening_base(child: &mut Child) -> String {
    listening_line(child, "harnx-review local mode listening on ").await
}

/// Reads stderr until the hosted listening line and returns the base URL of its bound address.
async fn hosted_listening_base(child: &mut Child) -> String {
    let rest = listening_line(child, "harnx-review listening on ").await;
    let addr = rest.split(';').next().unwrap();
    format!("http://{addr}/")
}

#[tokio::test]
async fn local_mode_rejects_hosted_only_options() {
    let root = tempfile::tempdir().unwrap();
    let token = root.path().join("token");
    std::fs::write(&token, "x").unwrap();
    let cases: [(&[&str], &str); 5] = [
        (
            &["--cache-root", "a", "--local-cache-base", "b"],
            "cannot be used with",
        ),
        (&["--addr", "0.0.0.0:0"], "loopback"),
        (&["--auth-config", "auth.yaml"], "--auth-config"),
        (&["--public-base", "http://127.0.0.1:9/"], "--public-base"),
        (
            &[
                "--github-app-id",
                "1",
                "--github-installation-id",
                "2",
                "--github-private-key-file",
                "key.pem",
            ],
            "GitHub App",
        ),
    ];
    for (args, message) in cases {
        let output = command(root.path())
            .arg("--local-mode")
            .args(args)
            .env("HARNX_NATS_URL", "nats://127.0.0.1:1")
            .stderr(Stdio::piped())
            .output()
            .await
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
}

#[tokio::test]
async fn local_process_starts_without_a_token_and_names_the_variable() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut child = command(f.git.root.path())
        .env("HARNX_REVIEW_LOCAL_MODE", "true")
        .env("HARNX_REVIEW_ADDR", "127.0.0.1:0")
        .env(
            "HARNX_REVIEW_GITHUB_TOKEN_FILE",
            f.git.root.path().join("missing-token"),
        )
        .env("HARNX_NATS_URL", f.config().nats_url)
        .env(
            "HARNX_REVIEW_LOCAL_CACHE_BASE",
            f.git.root.path().join("local-cache"),
        )
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = listening_base(&mut child).await;
    assert!(base.starts_with("http://127.0.0.1:"), "{base}");
    let client = client();
    let config: serde_json::Value = client
        .get(format!("{base}api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["public_base"], base);
    for path in [
        "api/auth/session",
        "api/compare?owner=owner&repo=repo&head=main",
    ] {
        // The listening line precedes the identity probe's result: until it lands, session
        // requests answer 503 `initializing`. Retry only that, then assert the final error.
        let error = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let response = client.get(format!("{base}{path}")).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
                let error: serde_json::Value = response.json().await.unwrap();
                if error["error"] != "initializing" {
                    return error;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{path}: still initializing after 30s"));
        assert_eq!(error["error"], "github_token_unavailable", "{path}");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .contains("HARNX_REVIEW_GITHUB_TOKEN_FILE"));
    }
    let instances = f.git.root.path().join("local-cache/harnx-review/instances");
    assert_eq!(std::fs::read_dir(instances).unwrap().count(), 2); // lock file + own dir
}

#[tokio::test]
async fn hosted_mode_ignores_nats_env_and_keeps_its_default_base() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut child = command(f.git.root.path())
        .arg("--addr")
        .arg("127.0.0.1:0")
        .arg("--cache-root")
        .arg(f.git.root.path().join("hosted-cache"))
        .arg("--github-token-file")
        .arg(f.git.root.path().join("token"))
        .env("HARNX_NATS_URL", f.config().nats_url)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let client = client();
    // The child binds its own port; read the bound address from its listening line.
    let base = hosted_listening_base(&mut child).await;
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            assert!(child.try_wait().unwrap().is_none());
            if client
                .get(format!("{base}healthz"))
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
    let config: serde_json::Value = client
        .get(format!("{base}api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["public_base"], "http://127.0.0.1:8086/");
    assert_eq!(config["auth_required"], true);
    // Without --auth-config nothing reads NATS: no session or review routes, content denied.
    let session = client
        .get(format!("{base}api/auth/session"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!session.contains("csrf_token"), "{session}");
    let response = client
        .get(format!("{base}api/compare?owner=owner&repo=repo&head=main"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    // Nothing under the local-mode default cache base (HOME points at the fixture root).
    for local_default in [".cache", "Library"] {
        assert!(!f.git.root.path().join(local_default).exists());
    }
}
