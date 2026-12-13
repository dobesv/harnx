// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::BashToolset;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, Toolset};
use std::os::unix::fs::PermissionsExt;
use tokio_util::sync::CancellationToken;

const FEEDBACK: &str = r#"{"progress":{"title":"feedback ready"},"reviewers":[{"login":"private-reviewer"}],"comments":[{"body":"private feedback","quote":"private source","replies":[{"body":"private reply"}]}]}"#;

struct CaptureFixture {
    root: tempfile::TempDir,
    server: BashServer,
    old_umask: libc::mode_t,
}

impl CaptureFixture {
    // qual:allow(unsafe) reason: "nextest isolates process-wide umask; no memory or pointer access"
    fn new() -> Self {
        harnx_core::require_nextest();
        // SAFETY: nextest runs each test in its own process. This only changes
        // file creation permissions, before any command or async task starts.
        let old_umask = unsafe { libc::umask(0o022) };
        // Bypass nextest's private TMPDIR: every physical ancestor must allow
        // other-user traversal, or that ancestor would hide the old log leak.
        let root = tempfile::Builder::new()
            .prefix("bash-capture-privacy-")
            .tempdir_in("/tmp")
            .unwrap();
        let physical = root.path().canonicalize().unwrap();
        let mut server = server_with_sandbox(vec![physical.clone()], disabled_sandbox_config());
        Arc::get_mut(&mut server.inner).unwrap().log_dir = physical.join("logs");
        // Deliberately searchable server parent: protection must be established
        // by next_exec_dir itself, not by this fixture or a private TMPDIR.
        std::fs::create_dir(&server.inner.log_dir).unwrap();
        for ancestor in server.inner.log_dir.ancestors() {
            assert_ne!(mode(ancestor) & 0o001, 0, "{}", ancestor.display());
        }
        Self {
            root,
            server,
            old_umask,
        }
    }

    fn toolset(&self) -> BashToolset {
        BashToolset::from_server(self.server.clone())
    }

    fn held_command(&self) -> String {
        format!(
            "printf '%s\\n' {feedback}; printf '%s\\n' {feedback} >&2; \
             while [ ! -f {release} ]; do sleep 0.01; done; exit 7",
            feedback = shell_words::quote(FEEDBACK),
            release = shell_words::quote(&self.root.path().join("release").to_string_lossy()),
        )
    }

    async fn captured_directory(&self) -> PathBuf {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let dirs: Vec<_> = std::fs::read_dir(&self.server.inner.log_dir)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect();
                if let [directory] = dirs.as_slice() {
                    let captured = ["stdout", "stderr"].iter().all(|stream| {
                        std::fs::read_to_string(directory.join(format!("{stream}.log")))
                            .is_ok_and(|text| text == format!("{FEEDBACK}\n"))
                    });
                    if captured {
                        return directory.clone();
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both private streams must be captured while command is held")
    }

    fn release(&self) {
        std::fs::write(self.root.path().join("release"), "").unwrap();
    }
}

impl Drop for CaptureFixture {
    // qual:allow(unsafe) reason: "restore nextest-isolated process umask after command completion"
    fn drop(&mut self) {
        // SAFETY: same isolated process as new(); no pointer or memory access.
        unsafe { libc::umask(self.old_umask) };
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

async fn capture_call(toolset: &BashToolset, tool: &str, args: Value) -> Value {
    toolset
        .invoke_with_context(ToolInvocation {
            tool: tool.into(),
            args,
            context: ToolInvocationContext::default(),
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap()
}

fn capture_text(result: &Value) -> &str {
    assert_ne!(result["isError"], true, "{result}");
    result["content"][0]["text"].as_str().unwrap()
}

fn assert_feedback_block(text: &str, stream: &str) {
    let block = text
        .split_once(&format!("<!-- start {stream} -->"))
        .unwrap()
        .1
        .split_once(&format!("<!-- end {stream} -->"))
        .unwrap()
        .0;
    assert!(block.contains(FEEDBACK), "{text}");
}

async fn assert_retained_feedback(toolset: &BashToolset, directory: &Path) {
    let execution_id = directory.file_name().unwrap().to_str().unwrap();
    for stream in ["stdout", "stderr"] {
        assert_eq!(
            std::fs::read_to_string(directory.join(format!("{stream}.log"))).unwrap(),
            format!("{FEEDBACK}\n")
        );
        let result = capture_call(
            toolset,
            "read_exec_log",
            json!({"execution_id":execution_id, "stream":stream, "line_numbers":false}),
        )
        .await;
        assert!(capture_text(&result).contains(FEEDBACK), "{result}");
    }
}

#[tokio::test]
async fn execution_directory_is_private_before_log_creation() {
    let fixture = CaptureFixture::new();
    let directory = fixture.server.next_exec_dir().unwrap();
    assert_eq!(mode(directory.path()), 0o700);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    let log = fixture.server.setup_exec_log().await.unwrap();
    assert_eq!(mode(&log.exec_dir), 0o700);
    assert_eq!(log.stdout_file.metadata().await.unwrap().len(), 0);
    assert_eq!(log.stderr_file.metadata().await.unwrap().len(), 0);
}

#[tokio::test]
async fn native_exec_and_spawn_keep_private_live_capture_and_rereads() {
    for tool in ["exec", "spawn"] {
        let fixture = CaptureFixture::new();
        let toolset = fixture.toolset();
        let caller = toolset.clone();
        let args = json!({"command":fixture.held_command(), "working_dir":fixture.root.path(),
            "timeout_secs":30, "diff":"none"});
        let task = tokio::spawn(async move { capture_call(&caller, tool, args).await });
        let directory = fixture.captured_directory().await;
        let execution_id = directory.file_name().unwrap().to_str().unwrap();
        assert_eq!(mode(&directory), 0o700, "{tool}");
        assert_retained_feedback(&toolset, &directory).await;
        fixture.release();
        let mut result = task.await.unwrap();
        if tool == "spawn" {
            assert_eq!(extract_field(capture_text(&result), "status"), "spawned");
            result = capture_call(
                &toolset,
                "wait",
                json!({"execution_id":execution_id, "seconds":10}),
            )
            .await;
        }
        let text = capture_text(&result);
        assert_eq!(extract_field(text, "exit_code"), "7");
        assert_feedback_block(text, "stdout");
        assert_feedback_block(text, "stderr");
        assert_retained_feedback(&toolset, &directory).await;
    }
}

#[tokio::test]
async fn plain_and_jsonl_templates_capture_privately_without_log_hints() {
    for policy in ["", "protocol: jsonl"] {
        let mut fixture = CaptureFixture::new();
        let template = template_new_message::template(policy, &fixture.held_command());
        let log_dir = fixture.server.inner.log_dir.clone();
        // Templates take no working_dir, so they run in the allowlist's default
        // directory. With system grants that is /Library on macOS, whose history
        // discovery outlasts captured_directory's bound. Grant only the fixture root.
        let mut allowlist = ResolvedAllowlist::new();
        assert!(allowlist.insert_rwx(fixture.root.path().canonicalize().unwrap()));
        fixture.server = BashServer::new_with_templates(
            SandboxConfig {
                allowlist: Arc::new(allowlist),
                ..fixture.server.inner.sandbox_config.clone()
            },
            vec![template],
        )
        .unwrap();
        Arc::get_mut(&mut fixture.server.inner).unwrap().log_dir = log_dir;
        let toolset = fixture.toolset();
        let caller = toolset.clone();
        let task = tokio::spawn(async move {
            capture_call(&caller, "test_template", json!({"timeout_secs":30})).await
        });
        let directory = fixture.captured_directory().await;
        assert_eq!(mode(&directory), 0o700, "{policy}");
        assert_retained_feedback(&toolset, &directory).await;
        fixture.release();
        let result = task.await.unwrap();
        let text = capture_text(&result);
        assert_eq!(extract_field(text, "exit_code"), "7");
        assert_feedback_block(text, "stderr");
        if policy == "protocol: jsonl" {
            assert!(!text.contains("<!-- start stdout -->"), "{text}");
        } else {
            assert_feedback_block(text, "stdout");
        }
        assert_retained_feedback(&toolset, &directory).await;
    }
}

#[tokio::test]
async fn new_server_log_parent_is_private_before_execution() {
    let fixture = CaptureFixture::new();
    std::fs::remove_dir(&fixture.server.inner.log_dir).unwrap();
    fixture.server.ensure_log_dir().await.unwrap();
    assert_eq!(mode(&fixture.server.inner.log_dir), 0o700);
    assert_eq!(
        std::fs::read_dir(&fixture.server.inner.log_dir)
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn log_directory_creation_failure_keeps_internal_error_context() {
    let fixture = CaptureFixture::new();
    std::fs::remove_dir(&fixture.server.inner.log_dir).unwrap();
    std::fs::write(&fixture.server.inner.log_dir, "not a directory").unwrap();
    let error = fixture
        .server
        .setup_exec_log()
        .await
        .err()
        .expect("I/O failure");
    assert_eq!(error.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
    assert!(
        error
            .message
            .starts_with("failed to create log directory '"),
        "{error}"
    );
}
