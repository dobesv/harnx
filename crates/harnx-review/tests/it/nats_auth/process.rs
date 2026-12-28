// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{fixture::AuthFixture, token_broker::TokenBroker};
use crate::local_mode::process::command;
use axum::http::StatusCode;
use futures_util::TryStreamExt;
use harnx_nats_common::leader_reads;
use harnx_review::auth::config::OAuthProvider;
use std::{process::Stdio, time::Duration};
use tokio::process::{Child, Command};

#[tokio::test]
async fn oauth_process_connects_with_harnx_nats_token_and_never_serves_anonymous_repo_data() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    // The child picks its own port, so the public base can't name it. Requests go to `served`.
    let base = "http://127.0.0.1/review/".to_owned();
    let broker = TokenBroker::new().await;
    let path = broker.auth_config(&f).await;
    let stderr_path = f.git.root.path().join("process.stderr");
    let stderr = std::fs::File::create(&stderr_path).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-review"));
    broker.authenticated_env(&mut command);
    let mut child = command
        .arg("--addr")
        .arg("127.0.0.1:0")
        .arg("--public-base")
        .arg(&base)
        .arg("--cache-root")
        .arg(f.git.root.path().join("process-cache"))
        .arg("--github-token-file")
        .arg(f.git.root.path().join("token"))
        .arg("--auth-config")
        .arg(&path)
        .stdout(Stdio::null())
        .stderr(stderr)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let served = wait_until_serving(&mut child, &client, &stderr_path).await;
    for path in [
        "api/auth/session",
        "api/compare?owner=owner&repo=repo&head=main",
    ] {
        let response = client.get(format!("{served}{path}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["error"],
            "authentication_required"
        );
    }
    let response = client
        .get(format!("{served}auth/login"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = url::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(
        location.origin().ascii_serialization(),
        "https://github.com"
    );
    assert!(location
        .query_pairs()
        .any(|(k, v)| k == "redirect_uri" && v == format!("{base}auth/callback")));
    assert!(response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .contains("Path=/review/"));
    for path in [
        served.trim_end_matches('/').to_owned(),
        served.clone(),
        format!("{served}owner/repo/compare/main...feature/name"),
    ] {
        let response = client.get(path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // The SPA's base comes from --public-base, with or without the trailing slash.
        assert!(response
            .text()
            .await
            .unwrap()
            .contains(&format!("<base href=\"{base}\"")));
    }
    // Read application-created state over a separate token-authenticated connection.
    // A bare healthz response alone wouldn't prove authenticated durable storage.
    let js = async_nats::jetstream::new(broker.client().await);
    // The tool server starts next to HTTP, so its bucket can appear after the first responses.
    wait_for_tool_buckets(&js).await;
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    let flows = js.get_key_value("harnx_review_oauth_flows").await.unwrap();
    let keys: Vec<String> = flows.keys().await.unwrap().try_collect().await.unwrap();
    assert_eq!(keys.len(), 1);
    assert!(leader_reads::get(&flows, &keys[0]).await.unwrap().is_some());
    let mut stream = js.get_stream("KV_harnx_review_oauth_flows").await.unwrap();
    assert_eq!(
        stream.info().await.unwrap().config.storage,
        async_nats::jetstream::stream::StorageType::File
    );
    assert_stderr(&broker, &stderr_path).await;
}

/// The base URL to send requests to, once the process answers its health check there.
async fn wait_until_serving(
    child: &mut Child,
    client: &reqwest::Client,
    stderr_path: &std::path::Path,
) -> String {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let stderr = tokio::fs::read_to_string(stderr_path).await.unwrap();
            assert!(child.try_wait().unwrap().is_none(), "{stderr}");
            if let Some(addr) = listening_addr(&stderr) {
                let served = format!("http://{addr}/review/");
                let health = client.get(format!("{served}healthz")).send().await;
                if health.is_ok_and(|r| r.status() == StatusCode::OK) {
                    return served;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the process never served its health check")
}

/// The address in a complete OAuth-mode listening line, once the process printed one.
fn listening_addr(stderr: &str) -> Option<&str> {
    let (_, rest) = stderr.split_once("harnx-review listening on ")?;
    Some(rest.split_once(';')?.0)
}

/// The process logged no secrets, and said attachments are off without --attachment-base.
async fn assert_stderr(broker: &TokenBroker, stderr_path: &std::path::Path) {
    let stderr = tokio::fs::read_to_string(stderr_path).await.unwrap();
    broker.assert_sanitized(&stderr);
    assert!(!stderr.contains(super::fixture::CLIENT_SECRET));
    assert!(!stderr.contains(crate::fixtures::TOKEN));
    // Without --attachment-base the server still starts; it only says attachments are off.
    assert!(
        stderr.contains(
            "plan attachments are disabled: set --attachment-base to a host other than the public base"
        ),
        "{stderr}"
    );
}

#[tokio::test]
async fn oauth_process_with_a_wrong_nats_token_exits_fast_without_leaking_it() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let broker = TokenBroker::new().await;
    let path = broker.auth_config(&f).await;
    let wrong = "wrong-nats-token-marker";
    let port = url::Url::parse(&broker.url).unwrap().port().unwrap();
    // async-nats ignores URL userinfo, but the printed error must not repeat it either.
    let with_userinfo = format!("nats://leak-user-marker:leak-pass-marker@127.0.0.1:{port}");
    for url in [broker.url.clone(), with_userinfo] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-review"));
        TokenBroker::nats_env(&mut command, &url, wrong);
        command
            .arg("--addr")
            .arg("127.0.0.1:0")
            .arg("--public-base")
            .arg("http://127.0.0.1/")
            .arg("--cache-root")
            .arg(f.git.root.path().join("process-cache"))
            .arg("--github-token-file")
            .arg(f.git.root.path().join("token"))
            .arg("--auth-config")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(15), command.output())
            .await
            .expect("a rejected NATS token must end startup within 15 seconds")
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("could not connect to NATS"), "{stderr}");
        broker.assert_sanitized(&stderr);
        for secret in [wrong, "leak-user-marker", "leak-pass-marker", url.as_str()] {
            assert!(!stderr.contains(secret), "NATS secret leaked: {secret}");
        }
    }
}

#[tokio::test]
async fn oauth_process_rejects_legacy_nats_keys_in_the_auth_config() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let config = f.config();
    let path = f.git.root.path().join("legacy-auth.json");
    tokio::fs::write(
        &path,
        serde_json::json!({
            "nats_url": f.nats_url(), "keyring_file": config.keyring_file,
            "provider": "oauth-app", "client_id": "test-client-id",
            "client_secret_file": config.client_secret_file,
        })
        .to_string(),
    )
    .await
    .unwrap();
    // No `HARNX_NATS_*` at all: the config's targeted error must come before the missing-URL one.
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-review"));
    TokenBroker::clear_nats_env(&mut command);
    command
        .arg("--addr")
        .arg("127.0.0.1:0")
        .arg("--cache-root")
        .arg(f.git.root.path().join("process-cache"))
        .arg("--github-token-file")
        .arg(f.git.root.path().join("token"))
        .arg("--auth-config")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("a legacy auth config must end startup within 15 seconds")
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "NATS settings moved to HARNX_NATS_* environment variables; remove nats_* from the auth config"
        ),
        "{stderr}"
    );
}

/// The default token file is there, but only local mode uses it. A hosted server must not start and
/// then fail every GitHub request.
#[tokio::test]
async fn oauth_process_without_github_credentials_fails_at_startup() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let root = f.git.root.path();
    let config = f.config();
    let path = root.join("auth.json");
    let auth = serde_json::json!({
        "keyring_file": config.keyring_file, "provider": "oauth-app",
        "client_id": "test-client-id", "client_secret_file": config.client_secret_file,
    });
    std::fs::write(&path, auth.to_string()).unwrap();
    // The Linux and the macOS config directory.
    for config_dir in [".config", "Library/Application Support"] {
        let dir = root.join(config_dir).join("harnx-review");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("github-token"), "x").unwrap();
    }
    let mut command = command(root);
    command
        .args(["--addr", "127.0.0.1:0", "--auth-config"])
        .arg(&path)
        .env("HARNX_REVIEW_CACHE_ROOT", root.join("process-cache"))
        .env("HARNX_NATS_URL", f.nats_url())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("missing credentials must end startup within 15 seconds")
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = "configure GitHub token file or complete GitHub App credentials";
    assert!(stderr.contains(message), "{stderr}");
}

/// `HARNX_NATS_URL` that isn't valid unicode (here with userinfo) must not be echoed.
#[cfg(unix)]
#[tokio::test]
async fn oauth_process_names_a_non_unicode_nats_url_without_printing_it() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let config = f.config();
    let path = f.git.root.path().join("auth.json");
    tokio::fs::write(
        &path,
        serde_json::json!({
            "keyring_file": config.keyring_file, "provider": "oauth-app",
            "client_id": "test-client-id", "client_secret_file": config.client_secret_file,
        })
        .to_string(),
    )
    .await
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-review"));
    TokenBroker::clear_nats_env(&mut command);
    command
        .env(
            "HARNX_NATS_URL",
            OsString::from_vec(
                b"nats://leak-user-marker:leak-pass-marker@127.0.0.1:1/\xff".to_vec(),
            ),
        )
        .arg("--addr")
        .arg("127.0.0.1:0")
        .arg("--cache-root")
        .arg(f.git.root.path().join("process-cache"))
        .arg("--github-token-file")
        .arg(f.git.root.path().join("token"))
        .arg("--auth-config")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("a bad HARNX_NATS_URL must end startup within 15 seconds")
        .unwrap();
    assert!(!output.status.success());
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        printed.contains("HARNX_NATS_URL is not valid unicode"),
        "{printed}"
    );
    for secret in ["leak-user-marker", "leak-pass-marker", "127.0.0.1:1"] {
        assert!(!printed.contains(secret), "NATS URL leaked: {secret}");
    }
}

/// OAuth mode always serves the reviews tools, so it opens the tool registry and the session
/// registrations. The process must still be running.
async fn wait_for_tool_buckets(js: &async_nats::jetstream::Context) {
    for bucket in [
        harnx_review::reviews::registrations::BUCKET,
        harnx_toolset_server::TOOL_REGISTRY_BUCKET,
    ] {
        tokio::time::timeout(Duration::from_secs(120), async {
            while js.get_key_value(bucket).await.is_err() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{bucket} is missing"));
    }
}

#[cfg(unix)]
mod served {
    use super::super::{fixture::AuthFixture, token_broker::TokenBroker};
    use crate::local_mode::process::served::{reviews_tool_error, ServedTools};
    use harnx_core::instance::{ServerScope, HARNX_SERVER_SCOPE};
    use harnx_review::auth::config::OAuthProvider;
    use std::process::Stdio;
    use tokio::process::Command;

    #[tokio::test]
    async fn oauth_process_serves_the_reviews_tools() {
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let broker = TokenBroker::new().await;
        let path = broker.auth_config(&f).await;
        let scope = ServerScope::new();
        // The test only talks to the tools over NATS, so the child binds any free port and the
        // public base is never dialed.
        let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-review"));
        broker.authenticated_env(&mut command);
        let mut child = command
            .arg("--addr")
            .arg("127.0.0.1:0")
            .arg("--public-base")
            .arg("http://127.0.0.1/")
            .arg("--cache-root")
            .arg(f.git.root.path().join("process-cache"))
            .arg("--github-token-file")
            .arg(f.git.root.path().join("token"))
            .arg("--auth-config")
            .arg(&path)
            .arg("--session-cluster")
            .arg("prod")
            .env(HARNX_SERVER_SCOPE, scope.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(f.git.root.path().join("tools.stderr")).unwrap())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let client = broker.client().await;
        let js = async_nats::jetstream::new(client.clone());
        let tools = tokio::select! {
            tools = ServedTools::registered(client, scope) => tools,
            status = child.wait() => panic!(
                "process exited early ({status:?}): {}",
                std::fs::read_to_string(f.git.root.path().join("tools.stderr")).unwrap()
            ),
        };
        js.get_key_value(harnx_review::reviews::registrations::BUCKET)
            .await
            .expect("hosted tools open the registrations bucket");

        let error = tools.link_until_ready(&"cd".repeat(32)).await;
        assert!(reviews_tool_error(&error), "{error}");

        tools.terminate_and_check_stopped(&mut child).await;
    }

    /// An auth config alone selects OAuth mode on the default 127.0.0.1:8086 with the reviews
    /// tools registered. Another process may already hold that port on a shared test host; the
    /// bind error then still proves which address OAuth mode chose.
    #[tokio::test]
    async fn auth_config_alone_starts_oauth_mode_on_the_default_addr() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let broker = TokenBroker::new().await;
        let path = broker.auth_config(&f).await;
        let scope = ServerScope::new();
        let mut command = crate::local_mode::process::command(f.git.root.path());
        broker.authenticated_env(&mut command);
        let mut child = command
            .arg("--cache-root")
            .arg(f.git.root.path().join("process-cache"))
            .arg("--github-token-file")
            .arg(f.git.root.path().join("token"))
            .arg("--auth-config")
            .arg(&path)
            .env(HARNX_SERVER_SCOPE, scope.as_str())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let mut seen = Vec::new();
        let listening = tokio::time::timeout(std::time::Duration::from_secs(120), async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if let Some(rest) = line.strip_prefix("harnx-review listening on ") {
                    assert!(rest.starts_with("127.0.0.1:8086;"), "{line}");
                    return true;
                }
                seen.push(line);
            }
            false
        })
        .await
        .unwrap();
        if !listening {
            let stderr = seen.join("\n");
            // Only a port someone else holds may skip the rest of the test.
            assert!(
                stderr.contains("bind review listener on 127.0.0.1:8086")
                    && stderr.contains("Address already in use"),
                "{stderr}"
            );
            return;
        }
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        let config: serde_json::Value = crate::local_mode::process::client()
            .get("http://127.0.0.1:8086/api/config")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(config["auth_required"], true);
        let tools = ServedTools::registered(broker.client().await, scope).await;
        tools.terminate_and_check_stopped(&mut child).await;
    }
}
