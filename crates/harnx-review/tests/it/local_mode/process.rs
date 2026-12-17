// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::nats_auth::fixture::AuthFixture;
use axum::http::StatusCode;
use harnx_review::auth::config::OAuthProvider;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

pub(crate) fn command(root: &Path) -> Command {
    configure(Command::new(env!("CARGO_BIN_EXE_harnx-review")), root)
}

/// Applies the harness environment to `command`: clears inherited `HARNX_REVIEW_*` and
/// `HARNX_NATS_*` variables, points `HOME` at `root`, and kills the child on drop.
pub(crate) fn configure(mut command: Command, root: &Path) -> Command {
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

pub(crate) fn client() -> reqwest::Client {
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
pub(crate) async fn listening_base(child: &mut Child) -> String {
    listening_line(child, "harnx-review local mode listening on ").await
}

/// Reads stderr until the hosted listening line and returns the base URL of its bound address.
pub(crate) async fn hosted_listening_base(child: &mut Child) -> String {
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
    let shared = f.git.root.path().join("local-cache/harnx-review");
    assert!(shared.join(".owner.lock").is_file());
    assert!(!shared.join("instances").exists());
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

/// Runs the `reviews` tool server in a child process. Unix-only: stopping it cleanly takes
/// SIGTERM.
#[cfg(unix)]
pub(crate) mod served {
    use super::{command, listening_base};
    use crate::nats_auth::fixture::AuthFixture;
    use futures_util::TryStreamExt;
    use harnx_core::instance::{ServerScope, HARNX_SERVER_SCOPE};
    use harnx_review::auth::config::OAuthProvider;
    use harnx_toolset::{ToolErrorPayload, ToolReply, HDR_CALL_ID, HDR_IDEMPOTENCY_KEY};
    use std::{process::Stdio, time::Duration};
    use tokio::process::{Child, Command};

    /// A `reviews` tool server running in a child process, reached over NATS.
    pub(crate) struct ServedTools {
        pub client: async_nats::Client,
        pub scope: ServerScope,
        identity: String,
    }

    impl ServedTools {
        /// Waits for the tool server to register under `scope`.
        pub(crate) async fn registered(client: async_nats::Client, scope: ServerScope) -> Self {
            let js = async_nats::jetstream::new(client.clone());
            let prefix = format!("{scope}.");
            let identity = tokio::time::timeout(Duration::from_secs(120), async {
                loop {
                    if let Ok(registry) = js
                        .get_key_value(harnx_toolset_server::TOOL_REGISTRY_BUCKET)
                        .await
                    {
                        let keys: Vec<String> =
                            registry.keys().await.unwrap().try_collect().await.unwrap();
                        if let Some(identity) =
                            keys.iter().find_map(|key| key.strip_prefix(&prefix))
                        {
                            return identity.to_owned();
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("reviews tools registered");
            Self {
                client,
                scope,
                identity,
            }
        }

        /// Calls `tool` the way a worker does, as session `storage_key` of `pantheon/atlas`.
        pub(crate) async fn call(
            &self,
            storage_key: &str,
            tool: &str,
            args: serde_json::Value,
        ) -> ToolReply {
            static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let call_id = format!(
                "review-test-{}",
                CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let request = serde_json::json!({
                "operation_id": call_id,
                "call_id": call_id,
                "tool": tool,
                "args": args,
                "parent_session_id": storage_key,
                "parent_agent": "pantheon/atlas",
                "parent_local_session_id": "abc123",
            });
            let mut headers = async_nats::HeaderMap::new();
            headers.insert(HDR_CALL_ID, call_id.as_str());
            headers.insert(HDR_IDEMPOTENCY_KEY, call_id.as_str());
            let message = tokio::time::timeout(
                Duration::from_secs(30),
                self.client.request_with_headers(
                    self.scope.tool_subject(&self.identity, tool),
                    headers,
                    serde_json::to_vec(&request).unwrap().into(),
                ),
            )
            .await
            .expect("tool reply in time")
            .unwrap();
            serde_json::from_slice(&message.payload).unwrap()
        }

        /// Calls `link` until the service finishes its startup identity check, and returns the
        /// first other error.
        pub(crate) async fn link_until_ready(&self, storage_key: &str) -> String {
            let args = serde_json::json!({"repo": "owner/repo", "head": "feature/name"});
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let error = recoverable(self.call(storage_key, "link", args.clone()).await);
                    if !error.starts_with("initializing") {
                        return error;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("the service finishes initializing")
        }

        /// Sends SIGTERM, then checks the process exits cleanly, which it only does after joining
        /// the tool server, and that nothing answers on the tool subjects any more.
        pub(crate) async fn terminate_and_check_stopped(&self, child: &mut Child) {
            let pid = child.id().unwrap().to_string();
            let status = Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .await
                .unwrap();
            assert!(status.success());
            let exit = tokio::time::timeout(Duration::from_secs(60), child.wait())
                .await
                .expect("process exits after SIGTERM")
                .unwrap();
            assert!(exit.success(), "{exit:?}");
            let error = self
                .client
                .request(self.scope.tool_subject(&self.identity, "link"), "{}".into())
                .await
                .unwrap_err();
            assert_eq!(
                error.kind(),
                async_nats::client::RequestErrorKind::NoResponders,
                "{error}"
            );
        }
    }

    /// Errors only the reviews toolset gives for a `link` from an unleased session.
    pub(crate) fn reviews_tool_error(error: &str) -> bool {
        ["session_not_leased", "github_"]
            .iter()
            .any(|prefix| error.starts_with(prefix))
    }

    fn recoverable(reply: ToolReply) -> String {
        match reply.result {
            Err(ToolErrorPayload::Recoverable(message)) => message,
            other => panic!("expected a recoverable tool error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn local_process_serves_the_reviews_tools_under_its_scope() {
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let scope = ServerScope::new();
        let mut child = command(f.git.root.path())
            .env("HARNX_REVIEW_LOCAL_MODE", "true")
            .env("HARNX_REVIEW_ADDR", "127.0.0.1:0")
            .env(
                "HARNX_REVIEW_GITHUB_TOKEN_FILE",
                f.git.root.path().join("token"),
            )
            .env("HARNX_NATS_URL", f.config().nats_url)
            .env(
                "HARNX_REVIEW_LOCAL_CACHE_BASE",
                f.git.root.path().join("local-cache"),
            )
            .env(HARNX_SERVER_SCOPE, scope.as_str())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        listening_base(&mut child).await;
        let client = async_nats::connect(f.config().nats_url).await.unwrap();
        let tools = ServedTools::registered(client, scope).await;

        // The call reaches the ReviewTools behind the process's NATS connection. Child processes
        // can't use the fixture's GitHub, so the answer is the token check's verdict or, once that
        // passes, the missing lease.
        let error = tools.link_until_ready(&"ab".repeat(32)).await;
        assert!(reviews_tool_error(&error), "{error}");

        tools.terminate_and_check_stopped(&mut child).await;
    }
}
