// SPDX-License-Identifier: MIT OR Apache-2.0

//! The PR waiter must not outlive a new message (as a template) or its overall deadline
//! (as a plain executable), even while a `gh` request is still in flight.

use super::process_wait::wait_until_gone;
use super::*;
use crate::server::protocol_reader::test_support::Recorder;
use crate::test_support::EnvVar;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, ToolProgressHandle, Toolset};
use std::os::unix::fs::PermissionsExt;
use tokio_util::sync::CancellationToken;

/// A waiter install whose `gh` records its pid and then hangs, like a held GitHub request.
struct WaiterInstall {
    root: tempfile::TempDir,
    package: PathBuf,
    scripts: PathBuf,
    gh_pid: PathBuf,
    overrides: Vec<(String, String)>,
}

impl WaiterInstall {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let package = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/pantheon")
            .canonicalize()
            .unwrap();
        let scripts = root.path().join("opt/waiter");
        std::fs::create_dir_all(&scripts).unwrap();
        for name in ["wait-for-pr-stable.sh", "wait-deadline.py"] {
            let destination = scripts.join(name);
            std::fs::copy(package.join("scripts").join(name), &destination).unwrap();
            std::fs::set_permissions(destination, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let gh_pid = root.path().join("gh.pid");
        let gh = scripts.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\necho $$ > {}\nexec sleep 600\n",
                shell_words::quote(&gh_pid.display().to_string())
            ),
        )
        .unwrap();
        std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let overrides = vec![
            ("HARNX_PACKAGE_DIR".into(), package.display().to_string()),
            (
                "PATH".into(),
                format!("{}:{}", scripts.display(), std::env::var("PATH").unwrap()),
            ),
        ];
        Self {
            root,
            package,
            scripts,
            gh_pid,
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

    /// Waits for the fake `gh` to start and returns its pid.
    async fn held_request(&self) -> i32 {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(text) = tokio::fs::read_to_string(&self.gh_pid).await {
                    if let Ok(pid) = text.trim().parse() {
                        return pid;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("waiter never called gh")
    }
}

async fn gone(pid: i32) {
    assert!(
        wait_until_gone(pid).await,
        "held gh request outlived the waiter"
    );
}

fn call(tool: &str, args: Value, context: ToolInvocationContext) -> ToolInvocation {
    ToolInvocation {
        tool: tool.into(),
        args,
        context,
        cancel: CancellationToken::new(),
    }
}

#[tokio::test]
async fn shipped_waiter_new_message_terminates_held_request_and_progress() {
    harnx_core::require_nextest();
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/pantheon");
    let _package_env = EnvVar::set("HARNX_PACKAGE_DIR", package.to_str().unwrap());
    let fixture = WaiterInstall::new();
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
                json!({"repo":"owner/repo", "branch":"feature/name",
                    "max_wait_seconds":300, "timeout_secs":30}),
                context,
            ))
            .await
            .unwrap();
        toolset.cleanup_log_dir().await.unwrap();
        result
    });
    let pid = fixture.held_request().await;
    message.cancel();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("template interruption must not wait for the overall deadline")
        .unwrap();
    gone(pid).await;
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(extract_field(text, "status"), "interrupted", "{text}");
    assert_eq!(extract_field(text, "stopped_by"), "new_message", "{text}");
    assert!(!text.contains("PR_STABLE"), "{text}");
    assert!(recorder.patches().iter().any(|patch| patch
        .markdown
        .as_deref()
        .is_some_and(|markdown| markdown.contains("Open pull request"))));
}

#[tokio::test]
async fn builtin_exec_waiter_bounds_held_request_and_ignores_new_message() {
    let fixture = WaiterInstall::new();
    let toolset = fixture.toolset(false).await;
    let message = CancellationToken::new();
    message.cancel();
    let recorder = Arc::new(Recorder::default());
    let command = format!(
        "{} --max-wait-seconds 1 --repo owner/repo --branch feature/name",
        shell_words::quote(
            &fixture
                .scripts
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
    .expect("overall deadline includes the in-flight request")
    .unwrap();
    let pid = fixture.held_request().await;
    gone(pid).await;
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(extract_field(text, "exit_code"), "2", "{text}");
    assert!(text.contains("PR_PENDING"), "{text}");
    assert!(!text.contains("PR_STABLE"), "{text}");
    assert!(!text.contains("stopped_by: new_message"), "{text}");
    assert!(recorder.patches().is_empty());
    toolset.cleanup_log_dir().await.unwrap();
}
