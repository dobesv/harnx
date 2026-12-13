// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::server::protocol_reader::test_support::Recorder;
use crate::test_support::EnvVar;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, ToolProgressHandle, Toolset};
use std::os::unix::fs::PermissionsExt;
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct HeldReview {
    url: String,
    received: Arc<Notify>,
    closed: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl HeldReview {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("review listener");
        let url = format!("http://{}/review/", listener.local_addr().unwrap());
        let received = Arc::new(Notify::new());
        let closed = Arc::new(Notify::new());
        let incoming = received.clone();
        let eof = closed.clone();
        let task = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.expect("review connection");
            let mut data = Vec::new();
            let mut chunk = [0; 8192];
            loop {
                let count = connection.read(&mut chunk).await.expect("request bytes");
                if count == 0 {
                    break;
                }
                data.extend_from_slice(&chunk[..count]);
                if data.windows(4).any(|window| window == b"\r\n\r\n") {
                    incoming.notify_one();
                }
                // Hold the actual connection open without sending HTTP headers.
            }
            eof.notify_one();
        });
        Self {
            url,
            received,
            closed,
            task,
        }
    }
}

impl Drop for HeldReview {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct WaiterInstall {
    root: tempfile::TempDir,
    package: PathBuf,
    client: PathBuf,
    overrides: Vec<(String, String)>,
}

impl WaiterInstall {
    fn new(url: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let package = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/pantheon")
            .canonicalize()
            .unwrap();
        let client = root.path().join("opt/harnx-review-client");
        let secrets = root.path().join("run/secrets/harnx-review");
        std::fs::create_dir_all(&client).unwrap();
        std::fs::create_dir_all(&secrets).unwrap();
        for name in [
            "wait-for-pr-stable.sh",
            "wait-review-channel.sh",
            "harnx-review-client.py",
        ] {
            let destination = client.join(name);
            std::fs::copy(package.join("scripts").join(name), &destination).unwrap();
            std::fs::set_permissions(destination, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let gh = client.join("gh");
        std::fs::write(&gh, "#!/bin/sh\nexit 91\n").unwrap();
        std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let token = secrets.join("token");
        std::fs::write(&token, "fixture-native-machine-token").unwrap();
        let overrides = vec![
            ("HARNX_PACKAGE_DIR".into(), package.display().to_string()),
            ("HARNX_REVIEW_BASE_URL".into(), url.into()),
            (
                "HARNX_REVIEW_TOKEN_FILE".into(),
                token.display().to_string(),
            ),
            (
                "PATH".into(),
                format!("{}:{}", client.display(), std::env::var("PATH").unwrap()),
            ),
        ];
        Self {
            root,
            package,
            client,
            overrides,
        }
    }

    async fn toolset(&self, templates: bool) -> crate::BashToolset {
        let mut config = disabled_sandbox_config();
        let mut allowlist = harnx_tool_allow::ResolvedAllowlist::new();
        allowlist.insert_rwx(self.root.path());
        config.allowlist = Arc::new(allowlist);
        config.env_overrides = self.overrides.clone();
        let templates = if templates {
            crate::discover_tool_templates(Some(&self.package), &[], &[]).unwrap()
        } else {
            vec![]
        };
        crate::BashToolset::new(config, templates).await.unwrap()
    }
}

fn call(tool: &str, args: Value, context: ToolInvocationContext) -> ToolInvocation {
    ToolInvocation {
        tool: tool.into(),
        args,
        context,
        cancel: CancellationToken::new(),
    }
}

async fn observed(signal: &Notify) {
    tokio::time::timeout(Duration::from_secs(10), signal.notified())
        .await
        .expect("held connection barrier");
}

#[tokio::test]
async fn shipped_waiter_new_message_terminates_held_review_request_and_progress() {
    harnx_core::require_nextest();
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/pantheon");
    let _package_env = EnvVar::set("HARNX_PACKAGE_DIR", package.to_str().unwrap());
    let http = HeldReview::start().await;
    let fixture = WaiterInstall::new(&http.url);
    let toolset = fixture.toolset(true).await;
    let recorder = Arc::new(Recorder::default());
    let message = CancellationToken::new();
    let context = ToolInvocationContext {
        progress: ToolProgressHandle::new(recorder.clone()),
        new_message: message.clone(),
        ..Default::default()
    };
    let task = tokio::spawn(async move {
        let result = toolset
            .invoke_with_context(call(
                "wait_for_pr_stable",
                json!({"repo":"owner/repo", "branch":"feature/name", "expected_sha":SHA,
                    "max_wait_seconds":300, "timeout_secs":30}),
                context,
            ))
            .await
            .unwrap();
        toolset.cleanup_log_dir().await.unwrap();
        result
    });
    observed(&http.received).await;
    message.cancel();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("template interruption must not wait for cloud deadline")
        .unwrap();
    observed(&http.closed).await;
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(extract_field(text, "status"), "interrupted", "{text}");
    assert_eq!(extract_field(text, "stopped_by"), "new_message", "{text}");
    assert!(!text.contains("PR_STABLE"), "{text}");
    assert!(!text.contains("fixture-native-machine-token"), "{text}");
    assert!(recorder.patches().iter().any(|patch| patch
        .markdown
        .as_deref()
        .is_some_and(|markdown| markdown.contains("Open pull request"))));
}

#[tokio::test]
async fn native_builtin_installed_waiter_bounds_held_request_and_ignores_new_message() {
    let http = HeldReview::start().await;
    let fixture = WaiterInstall::new(&http.url);
    let toolset = fixture.toolset(false).await;
    let message = CancellationToken::new();
    message.cancel();
    let recorder = Arc::new(Recorder::default());
    let command = format!(
        "{} --max-wait-seconds 1 --repo owner/repo --branch feature/name --expected-sha {SHA}",
        shell_words::quote(
            &fixture
                .client
                .join("wait-for-pr-stable.sh")
                .display()
                .to_string()
        )
    );
    let context = ToolInvocationContext {
        new_message: message,
        progress: ToolProgressHandle::new(recorder.clone()),
        ..Default::default()
    };
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        toolset.invoke_with_context(call(
            "exec",
            json!({"command":command, "working_dir":fixture.root.path(), "timeout_secs":10,
                "on_overflow":"head_tail", "diff":"none"}),
            context,
        )),
    )
    .await
    .expect("overall deadline includes in-flight request")
    .unwrap();
    observed(&http.received).await;
    observed(&http.closed).await;
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(extract_field(text, "exit_code"), "2", "{text}");
    assert!(text.contains("PR_PENDING"), "{text}");
    assert!(!text.contains("PR_STABLE"), "{text}");
    assert!(!text.contains("stopped_by: new_message"), "{text}");
    assert!(recorder.patches().is_empty());
    toolset.cleanup_log_dir().await.unwrap();
}
