//! Pantheon's GitHub comment templates (`gh_issue_comment`, `gh_pr_comment`,
//! `gh_pr_reply`) run against a fake `gh` on PATH. The fake records its argv
//! and stdin so the tests can check the exact command and that the body
//! arrives byte for byte.
#![cfg(unix)]

use harnx_bash_tools::{discover_tool_templates, BashToolset};
use harnx_sandbox_common::SandboxConfig;
use harnx_tool_allow::ResolvedAllowlist;
use harnx_toolset::{ToolInvokeError, Toolset};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const TEMPLATES: [&str; 3] = ["gh_issue_comment", "gh_pr_comment", "gh_pr_reply"];

/// Leading dashes, quotes, shell syntax, markup, a backslash and trailing
/// newlines: everything a careless shell binding would mangle.
const BODY: &str = "--body=x -f 'single' \"double\" $(echo pwned) `id` $HOME <b>&amp;</b> \\n\n\n";

/// Thread root the fake returns for `gh_pr_reply`'s parent lookup by default:
/// the comment being answered is itself the first comment of its thread.
const COMMENT_ID: &str = "2468013579";

/// Records each call's argv as `argv.<n>` and any stdin it reads. A call with
/// `--jq` is `gh_pr_reply`'s parent lookup: it prints `$GH_STUB_LOOKUP` (what
/// gh's built-in jq would print) or fails with `$GH_STUB_LOOKUP_EXIT`. Any
/// other call prints `$GH_STUB_OUTPUT` and exits with `$GH_STUB_EXIT`.
const FAKE_GH: &str = r#"#!/usr/bin/env bash
set -eu
n=$(( $(cat "$GH_STUB_DIR/calls" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$GH_STUB_DIR/calls"
: > "$GH_STUB_DIR/argv.$n"
for arg in "$@"; do printf '%s\0' "$arg" >> "$GH_STUB_DIR/argv.$n"; done
for arg in "$@"; do
  case "$arg" in -|*=@-) cat > "$GH_STUB_DIR/stdin" ;; esac
done
for arg in "$@"; do
  if [ "$arg" = "--jq" ]; then
    if [ "$GH_STUB_LOOKUP_EXIT" != 0 ]; then
      echo "gh: Not Found (HTTP 404)" >&2
      exit "$GH_STUB_LOOKUP_EXIT"
    fi
    printf '%s\n' "$GH_STUB_LOOKUP"
    exit 0
  fi
done
printf '%s\n' "$GH_STUB_OUTPUT"
echo "stub stderr" >&2
exit "$GH_STUB_EXIT"
"#;

struct Stub {
    dir: tempfile::TempDir,
    toolset: BashToolset,
}

impl Stub {
    async fn new(output: &str, exit: i32) -> Self {
        Self::with_lookup(output, exit, COMMENT_ID, 0).await
    }

    /// `lookup`/`lookup_exit` answer `gh_pr_reply`'s thread-root lookup.
    async fn with_lookup(output: &str, exit: i32, lookup: &str, lookup_exit: i32) -> Self {
        let dir = tempfile::tempdir().expect("stub directory");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        let gh = bin.join("gh");
        std::fs::write(&gh, FAKE_GH).expect("write fake gh");
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").expect("PATH"),
        )))
        .expect("PATH");
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_rwx(dir.path());
        let config = SandboxConfig {
            enabled: false,
            allowlist: Arc::new(allowlist),
            extra_env_passthrough: vec![],
            env_overrides: vec![
                ("PATH".into(), path.to_string_lossy().into_owned()),
                (
                    "GH_STUB_DIR".into(),
                    dir.path().to_string_lossy().into_owned(),
                ),
                ("GH_STUB_OUTPUT".into(), output.into()),
                ("GH_STUB_EXIT".into(), exit.to_string()),
                ("GH_STUB_LOOKUP".into(), lookup.into()),
                ("GH_STUB_LOOKUP_EXIT".into(), lookup_exit.to_string()),
            ],
            sandbox_run_path: PathBuf::from("harnx-sandbox-exec"),
        };
        let toolset = BashToolset::new(config, templates())
            .await
            .expect("build toolset");
        Self { dir, toolset }
    }

    async fn call(&self, tool: &str, args: Value) -> Value {
        super::script_results::call(&self.toolset, tool, args, true).await
    }

    /// Every gh invocation's argv, in call order.
    fn calls(&self) -> Vec<Vec<String>> {
        let count = std::fs::read_to_string(self.dir.path().join("calls"))
            .map_or(0, |count| count.trim().parse().expect("call count"));
        (1..=count)
            .map(|n| {
                let bytes = std::fs::read(self.dir.path().join(format!("argv.{n}"))).unwrap();
                bytes
                    .split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .map(|arg| String::from_utf8(arg.to_vec()).expect("utf-8 arg"))
                    .collect()
            })
            .collect()
    }

    fn stdin(&self) -> Option<Vec<u8>> {
        std::fs::read(self.dir.path().join("stdin")).ok()
    }
}

fn template_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/pantheon/bash_tools")
}

fn templates() -> Vec<harnx_bash_tools::ToolTemplate> {
    let files: Vec<_> = TEMPLATES
        .iter()
        .map(|name| template_dir().join(format!("{name}.yaml")))
        .collect();
    discover_tool_templates(None, &files, &[]).expect("shipped comment templates")
}

fn args(tool: &str) -> Value {
    let mut args = json!({"repo": "dobesv/harnx", "number": 3336, "body": BODY});
    if tool == "gh_pr_reply" {
        args["comment_id"] = json!(COMMENT_ID.parse::<u64>().unwrap());
    }
    args
}

#[tokio::test]
async fn gh_comment_templates_declare_strict_schemas() {
    let stub = Stub::new("", 0).await;
    let tools = stub.toolset.tools();
    for name in TEMPLATES {
        let spec = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} not registered"));
        let schema = &spec.input_schema;
        assert_eq!(schema["additionalProperties"], json!(false), "{name}");
        let mut required: Vec<_> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        required.sort_unstable();
        let expected = if name == "gh_pr_reply" {
            vec!["body", "comment_id", "number", "repo"]
        } else {
            vec!["body", "number", "repo"]
        };
        assert_eq!(required, expected, "{name}");
        assert!(
            spec.description.contains("attribution footer")
                && spec.description.contains("exit_code"),
            "{name}: {}",
            spec.description
        );

        for (bad, why) in [
            (json!({"session_id": "forged"}), "unknown argument"),
            (json!({"agent": "forged"}), "unknown argument"),
            (
                json!({"env": [{"name": "X", "value": "y"}]}),
                "unknown argument",
            ),
            (json!({"number": 0}), "number below 1"),
            (json!({"repo": "not a repo"}), "bad repo"),
            (json!({"body": ""}), "empty body"),
        ] {
            let mut call = args(name);
            call.as_object_mut()
                .unwrap()
                .extend(bad.as_object().unwrap().clone());
            let error = stub
                .toolset
                .invoke(name, call, CancellationToken::new())
                .await
                .expect_err(why);
            assert!(
                matches!(error, ToolInvokeError::Recoverable(_)),
                "{name} {why}: {error}"
            );
        }
        let mut missing = args(name);
        missing.as_object_mut().unwrap().remove("body");
        stub.toolset
            .invoke(name, missing, CancellationToken::new())
            .await
            .expect_err("missing body");
    }
    assert!(
        stub.stdin().is_none() && stub.calls().is_empty(),
        "a rejected call ran gh"
    );
    let _ = stub.toolset.cleanup_log_dir().await;
}

#[tokio::test]
async fn gh_comment_templates_pass_exact_argv_and_body() {
    for name in TEMPLATES {
        let url = "https://github.com/dobesv/harnx/issues/3336#issuecomment-1";
        let stub = Stub::new(url, 0).await;
        let result = stub.call(name, args(name)).await;
        let fields = &result["structuredContent"];
        assert_eq!(fields["exit_code"], 0, "{name}: {result}");
        assert_eq!(fields["stdout"], format!("{url}\n"), "{name}");
        assert_ne!(result["isError"], true, "{name}");

        let calls = stub.calls();
        match name {
            "gh_issue_comment" | "gh_pr_comment" => {
                let kind = if name == "gh_issue_comment" {
                    "issue"
                } else {
                    "pr"
                };
                assert_eq!(
                    calls,
                    [[
                        kind,
                        "comment",
                        "3336",
                        "--repo=dobesv/harnx",
                        "--body-file",
                        "-"
                    ]],
                    "{name}"
                );
                assert_eq!(stub.stdin().as_deref(), Some(BODY.as_bytes()), "{name}");
            }
            _ => {
                assert_eq!(calls, reply_calls(COMMENT_ID), "{name}");
                assert_eq!(stub.stdin().as_deref(), Some(BODY.as_bytes()), "{name}");
            }
        }
        let _ = stub.toolset.cleanup_log_dir().await;
    }
}

#[tokio::test]
async fn gh_comment_templates_report_gh_failure_as_exit_code() {
    for name in TEMPLATES {
        let stub = Stub::new("HTTP 404: Not Found", 1).await;
        let result = stub.call(name, args(name)).await;
        let fields = &result["structuredContent"];
        assert_eq!(fields["exit_code"], 1, "{name}: {result}");
        assert_eq!(fields["stdout"], "HTTP 404: Not Found\n", "{name}");
        assert_eq!(fields["stderr"], "stub stderr\n", "{name}");
        let _ = stub.toolset.cleanup_log_dir().await;
    }
}

/// The thread-root lookup for [`COMMENT_ID`], then the POST to `root`'s
/// replies endpoint with the body on stdin.
fn reply_calls(root: &str) -> Vec<Vec<String>> {
    [
        vec![
            "api".to_string(),
            format!("repos/dobesv/harnx/pulls/comments/{COMMENT_ID}"),
            "--jq".to_string(),
            ".in_reply_to_id // .id".to_string(),
        ],
        vec![
            "api".to_string(),
            "--method".to_string(),
            "POST".to_string(),
            format!("repos/dobesv/harnx/pulls/3336/comments/{root}/replies"),
            "-F".to_string(),
            "body=@-".to_string(),
        ],
    ]
    .into()
}

/// A `comment_id` that is itself a reply is answered on its thread: GitHub
/// rejects `comments/<id>/replies` unless `<id>` starts the thread.
#[tokio::test]
async fn gh_pr_reply_posts_to_the_thread_root_of_a_reply() {
    let stub = Stub::with_lookup("{}", 0, "1357913579", 0).await;
    let result = stub.call("gh_pr_reply", args("gh_pr_reply")).await;
    assert_eq!(result["structuredContent"]["exit_code"], 0, "{result}");
    assert_eq!(stub.calls(), reply_calls("1357913579"));
    assert_eq!(stub.stdin().as_deref(), Some(BODY.as_bytes()));
    let _ = stub.toolset.cleanup_log_dir().await;
}

/// A failed or unusable thread-root lookup surfaces as a nonzero exit_code and
/// nothing is posted.
#[tokio::test]
async fn gh_pr_reply_lookup_failure_posts_nothing() {
    for (lookup, lookup_exit, stderr) in [
        ("", 1, "gh: Not Found (HTTP 404)"),
        ("null", 0, "could not resolve review comment 2468013579"),
        (
            "12; rm -rf /",
            0,
            "could not resolve review comment 2468013579",
        ),
    ] {
        let stub = Stub::with_lookup("posted", 0, lookup, lookup_exit).await;
        let result = stub.call("gh_pr_reply", args("gh_pr_reply")).await;
        let fields = &result["structuredContent"];
        assert_ne!(fields["exit_code"], 0, "{lookup:?}: {result}");
        assert!(
            fields["stderr"].as_str().unwrap().contains(stderr),
            "{lookup:?}: {result}"
        );
        let calls = stub.calls();
        assert_eq!(calls.len(), 1, "{lookup:?}: posted anyway: {calls:?}");
        assert_eq!(calls[0][2], "--jq", "{lookup:?}");
        assert!(stub.stdin().is_none(), "{lookup:?}: body was sent");
        let _ = stub.toolset.cleanup_log_dir().await;
    }
}
