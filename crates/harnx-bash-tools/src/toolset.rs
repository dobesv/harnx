use crate::script_schema;
use crate::server::{
    exec_script_output, pending_script_output, read_log_script_output, BashServer,
    ExecCommandParams, ReadExecLogParams, RollbackParams, SpawnCommandParams, StatusParams,
    TerminateParams, WaitParams,
};
use crate::tool_template::{OnUserMessage, ToolTemplate};
use crate::tool_templates;
use async_trait::async_trait;
use harnx_sandbox_common::SandboxConfig;
use harnx_toolset::{
    CoalesceRule, ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolProgressHandle,
    ToolProgressKind, ToolSpec, Toolset,
};
use rmcp::model::{CallToolResult, ErrorData, Tool};
use rmcp::schemars::JsonSchema;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

tokio::task_local! {
    /// Per-invocation token; foreground commands kill and reap before returning.
    pub(crate) static INVOCATION_CANCEL: CancellationToken;
    /// Transport facts about a native invocation: the new-message signal that
    /// ends `wait`, spawn's nested wait, and opted-in foreground templates early,
    /// and where spawn records the process it started.
    static INVOCATION_CONTEXT: ToolInvocationContext;
}

/// The running call's new-message signal. Outside a native invocation (the
/// MCP route) it never fires.
pub(crate) fn invocation_new_message() -> CancellationToken {
    INVOCATION_CONTEXT
        .try_with(|context| context.new_message.clone())
        .unwrap_or_default()
}

/// The running call's live progress sink. Outside a native invocation (the
/// MCP route) it discards updates. Task-locals don't cross `tokio::spawn`, so
/// call this in the invocation's task and move the handle into spawned work.
pub(crate) fn invocation_progress() -> ToolProgressHandle {
    INVOCATION_CONTEXT
        .try_with(|context| context.progress.clone())
        .unwrap_or_default()
}

/// Whether this invocation's caller asked for a script-style result. False
/// outside an invocation's task, including inside spawned tasks: task-locals
/// don't cross `tokio::spawn`, so call this in the invocation's task.
pub(crate) fn invocation_wants_structured_result() -> bool {
    INVOCATION_CONTEXT
        .try_with(ToolInvocationContext::wants_structured_result)
        .unwrap_or(false)
}

/// Native dispatch will finalize metadata and consume deferred result budgets.
pub(crate) fn invocation_has_context() -> bool {
    INVOCATION_CONTEXT.try_with(|_| ()).is_ok()
}

/// How long the running call may wait before it must stop for the caller's run
/// deadline. `None` outside a native invocation (the MCP route has no run
/// context) or when the caller has no deadline.
pub(crate) fn invocation_wait_bound() -> Option<std::time::Duration> {
    INVOCATION_CONTEXT
        .try_with(|context| context.run_context.as_ref()?.wait_bound())
        .ok()
        .flatten()
}

/// Record `value` as the running call's partial result. Best effort: a failed
/// record costs the call only what it would hand back if it then failed.
pub(crate) async fn record_partial_result(value: Value) {
    let Ok(context) = INVOCATION_CONTEXT.try_with(Clone::clone) else {
        return;
    };
    if let Err(error) = context.record_partial_result(value).await {
        log::warn!("could not record bash partial result: {error:#}");
    }
}

/// Native toolset for sandboxed command execution and process management.
#[derive(Clone)]
pub struct BashToolset {
    server: BashServer,
}

impl BashToolset {
    /// Build a toolset from resolved filesystem permissions and sandbox configuration.
    pub async fn new(
        sandbox_config: SandboxConfig,
        templates: Vec<ToolTemplate>,
    ) -> anyhow::Result<Self> {
        let server = BashServer::new_with_templates(sandbox_config, templates)?;
        server.initialize_allowlist().await;
        Ok(Self { server })
    }

    /// A toolset over an already configured server. Gated like the server
    /// tests that call it, which don't build on Windows.
    #[cfg(all(test, not(target_os = "windows")))]
    pub(crate) fn from_server(server: BashServer) -> Self {
        Self { server }
    }

    /// Remove temporary execution logs created by this toolset instance.
    pub async fn cleanup_log_dir(&self) -> std::io::Result<()> {
        self.server.cleanup_log_dir().await
    }
}

fn input_schema<T: JsonSchema + 'static>() -> Value {
    Tool::new("schema", "schema", Map::new())
        .with_input_schema::<T>()
        .schema_as_json_value()
}

fn spec<T: JsonSchema + 'static>(
    name: &str,
    description: &str,
    call_template: &str,
    timeout_secs: Option<u64>,
) -> ToolSpec {
    // All bash tools are Execute kind
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: name.to_string(),
        description: description.to_string(),
        input_schema: input_schema::<T>(),
        idempotent_hint: false,
        read_only_hint: false,
        timeout_secs,
        meta: None,
    }
    .with_call_template(call_template)
    .with_kind(ToolProgressKind::Execute)
}

fn map_result(result: Result<CallToolResult, ErrorData>) -> Result<Value, ToolInvokeError> {
    match result {
        Ok(result) => serde_json::to_value(result).map_err(|err| {
            ToolInvokeError::Fatal(format!("failed to serialize tool result: {err}"))
        }),
        Err(err) => Err(ToolInvokeError::Recoverable(err.message.to_string())),
    }
}

/// The name the host registers this toolset under; its tools are
/// `<name>_exec`, `<name>_read_exec_log` and so on.
pub(crate) const TOOLSET_NAME: &str = "bash";

/// The same `rollback_file` wording the filesystem server advertises, so both
/// toolsets describe the same semantics. Keep them in sync.
const ROLLBACK_FILE_DESCRIPTION: &str = "Restore the files recorded in a harnx history snapshot into the working tree. The commit_id is a snapshot id, in full or as a prefix of at least 7 hex digits. The first id on a summary line is the state before that change and the second is the state after it; the 'commit' line of a full diff is the state after. Only the paths recorded in the snapshot are restored, as uncommitted working-tree changes: paths absent from the snapshot are kept, and HEAD, refs and the index are not moved. A snapshot with an empty tree restores nothing, so it cannot undo a file creation. To undo one change, reverse-apply its diff with the repository and ids from the summary line: git -C <repo> diff --binary <before> <after> | git -C <repo> apply -R.";

/// Canonical specifications for the built-in bash tools.
///
/// Proxy toolsets use these definitions so their schemas and display metadata
/// remain aligned with the sandbox-local implementation.
pub fn builtin_tool_specs() -> Vec<ToolSpec> {
    vec![
        spec::<ExecCommandParams>(
            "exec",
            "Execute a command and return truncated combined stdout/stderr. When output is cropped, stdout/stderr temp log files are included for later retrieval. Prefer head_lines/tail_lines/max_output_bytes params over piping to head/tail in the command string. Supports shebang lines: if the command starts with #!, the script is written to a temp file and executed with the named interpreter (python3, node, ruby, etc.) — prefer this over python3 -c or node -e for multi-line scripts.",
            tool_templates::EXEC_CALL,
            Some(0),
        )
        .with_script_output(exec_script_output())
        .with_output_schema(script_schema::exec_schema()),
        spec::<ReadExecLogParams>(
            "read_exec_log",
            "Read a temp stdout/stderr log file generated by this bash server. Use execution_id from exec/wait response with stream 'stdout' or 'stderr'. Supports offset/limit/tail/grep/head_lines/tail_lines/max_output_bytes, but only for server-owned temp logs.",
            tool_templates::READ_EXEC_LOG_CALL,
            None,
        )
        .with_script_output(read_log_script_output())
        .with_output_schema(script_schema::read_log_schema())
        .with_coalesce(CoalesceRule::new(["execution_id", "stream"])),
        spec::<SpawnCommandParams>(
            "spawn",
            "Spawn a background command, optionally waiting for completion with nested 'wait' options. Omit 'wait' to return an execution_id and log paths immediately. With 'wait', return completed results or partial output on expiry without stopping the process; use the 'wait' tool for more waiting, 'status' to check without waiting, or 'terminate' to stop it. 'wait: {}' waits up to 240 seconds; 'wait.seconds' sets 1 to 240 seconds and 'wait.forever: true' waits until the process exits. A new message for you may end the wait early with 'stopped_by: new_message'; the process keeps running. 'stopped_by: caller_deadline' means your own run deadline is near: report now instead of waiting again. 'timeout_secs' (1 to 86400, default 86400) kills the process at its deadline, which is separate from any wait. Nested head_lines/tail_lines/max_output_bytes/grep filter output. Output is written to separate stdout.log and stderr.log files. Supports shebang lines: if the command starts with #!, the script is executed with the named interpreter automatically.",
            tool_templates::SPAWN_CALL,
            Some(0),
        )
        .with_script_output(pending_script_output())
        .with_output_schema(script_schema::pending_schema())
        .with_stop_on_new_message(),
        spec::<StatusParams>(
            "status",
            "Report a spawned background process's current state without waiting: running (with how long it has run), exited with its exit code, or killed at its timeout_secs deadline. Returns output metrics and truncated output. Use head_lines/tail_lines/grep to filter output.",
            tool_templates::STATUS_CALL,
            None,
        )
        .with_script_output(pending_script_output())
        .with_output_schema(script_schema::pending_schema())
        .with_coalesce(CoalesceRule::new(["execution_id"])),
        spec::<WaitParams>(
            "wait",
            "Wait for a spawned background process to exit. Returns the exit code, output metrics, and truncated output. 'seconds' (1 to 240, default 240) bounds the wait; if the process has not exited by then, returns its current status and partial output without killing it. 'forever: true' waits until the process exits. A new message for you may end the wait early with 'stopped_by: new_message'; the process keeps running. 'stopped_by: caller_deadline' means your own run deadline is near: report now instead of waiting again. Use the 'status' tool to check without waiting. Use head_lines/tail_lines/grep to filter output rather than post-processing with shell tools.",
            tool_templates::WAIT_CALL,
            Some(0),
        )
        .with_script_output(pending_script_output())
        .with_output_schema(script_schema::pending_schema())
        .with_stop_on_new_message()
        .with_coalesce(CoalesceRule::new(["execution_id"])),
        spec::<TerminateParams>(
            "terminate",
            "Send a signal to a spawned background process. Default signal is SIGTERM. Supported signals: SIGTERM, SIGKILL, SIGINT, SIGHUP.",
            tool_templates::TERMINATE_CALL,
            None,
        ),
        spec::<RollbackParams>(
            "rollback_file",
            ROLLBACK_FILE_DESCRIPTION,
            tool_templates::ROLLBACK_FILE_CALL,
            None,
        ),
    ]
}

#[async_trait]
impl Toolset for BashToolset {
    fn name(&self) -> &str {
        TOOLSET_NAME
    }

    fn default_mcp_http_port(&self) -> u16 {
        3002
    }

    fn tools(&self) -> Vec<ToolSpec> {
        let mut tools = builtin_tool_specs();
        tools.extend(self.server.tool_templates().map(|(name, registered)| {
            let spec = ToolSpec {
                cancellation_guarantee: Default::default(),
                name: name.clone(),
                description: registered.description.clone(),
                input_schema: Value::Object(registered.input_schema.clone()),
                idempotent_hint: false,
                read_only_hint: false,
                timeout_secs: Some(0),
                meta: None,
            }
            .with_call_template(&tool_templates::command_template_call(name));
            // A protocol template's stdout carries progress messages, so only
            // its stderr is a result.
            let spec = if registered.protocol.is_none() {
                spec.with_script_output(exec_script_output())
                    .with_output_schema(script_schema::exec_schema())
            } else {
                spec
            };
            if registered.on_user_message == OnUserMessage::Terminate {
                spec.with_stop_on_new_message()
            } else {
                spec
            }
        }));
        tools
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        if cancel.is_cancelled() {
            return Err(ToolInvokeError::Fatal("tool call cancelled".into()));
        }
        let invocation =
            INVOCATION_CANCEL.scope(cancel.clone(), self.server.invoke_tool_value(tool, args));
        let result = if matches!(tool, "wait" | "status" | "read_exec_log") {
            tokio::select! {
                result = invocation => result,
                _ = cancel.cancelled() => return Err(ToolInvokeError::Fatal("tool call cancelled".into())),
            }
        } else {
            invocation.await
        };
        if cancel.is_cancelled() {
            Err(ToolInvokeError::Fatal("tool call cancelled".into()))
        } else {
            map_result(result)
        }
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        let ToolInvocation {
            tool,
            args,
            context,
            cancel,
        } = invocation;
        INVOCATION_CONTEXT
            .scope(context, self.invoke(&tool, args, cancel))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_tool_allow::ResolvedAllowlist;
    use serde_json::json;
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::process::Command;
    use std::sync::Arc;

    #[test]
    fn maps_all_server_errors_to_recoverable() {
        let internal = map_result(Err(ErrorData::internal_error("server failed", None)));
        assert!(matches!(internal, Err(ToolInvokeError::Recoverable(_))));

        let invalid = map_result(Err(ErrorData::invalid_params("bad input", None)));
        assert!(matches!(invalid, Err(ToolInvokeError::Recoverable(_))));
    }

    fn sandbox_config(enabled: bool) -> SandboxConfig {
        SandboxConfig {
            enabled,
            allowlist: Arc::new(ResolvedAllowlist::new()),
            extra_env_passthrough: vec![],
            env_overrides: vec![],
            sandbox_run_path: PathBuf::from("harnx-sandbox-exec"),
        }
    }

    async fn test_toolset(
        paths: Vec<PathBuf>,
        mut config: SandboxConfig,
        _legacy_default: bool,
    ) -> BashToolset {
        let mut allowlist = ResolvedAllowlist::new();
        for path in paths {
            allowlist.insert_rwx(path);
        }
        config.allowlist = Arc::new(allowlist);
        BashToolset::new(config, Vec::new()).await.unwrap()
    }

    #[cfg(unix)]
    fn git(directory: &std::path::Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    fn observation(result: &Value) -> harnx_core::execution_context::ExecutionContextObservation {
        serde_json::from_value(
            result["_meta"][harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE].clone(),
        )
        .expect("execution-context observation")
    }

    #[cfg(unix)]
    fn content_field(result: &Value, field: &str) -> String {
        let text = result["content"][0]["text"].as_str().expect("text result");
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{field}: ")))
            .map(|value| value.trim_matches('\'').to_string())
            .unwrap_or_else(|| panic!("missing {field} in {text}"))
    }

    #[tokio::test]
    async fn exposes_exact_bash_tools() {
        let root = tempfile::tempdir().unwrap();
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;

        assert_eq!(toolset.name(), "bash");
        let tools = toolset.tools();
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            crate::server::BUILTIN_TOOL_NAMES
        );
        assert!(tools.iter().all(|tool| {
            tool.input_schema.get("type") == Some(&json!("object"))
                && !tool.idempotent_hint
                && !tool.read_only_hint
        }));
        // Spawn's default nested wait is 240s, beyond the transport's 60s fallback.
        for name in ["exec", "spawn", "wait"] {
            assert_eq!(
                tools
                    .iter()
                    .find(|tool| tool.name == name)
                    .unwrap()
                    .timeout_secs,
                Some(0),
                "{name} must not have a transport deadline"
            );
        }
        assert!(tools
            .iter()
            .filter(|tool| !matches!(tool.name.as_str(), "exec" | "spawn" | "wait"))
            .all(|tool| tool.timeout_secs.is_none()));
    }

    #[test]
    fn polling_tools_declare_coalesce_rules() {
        let specs = builtin_tool_specs();
        let rule = |name: &str| {
            specs
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .coalesce_rule()
                .unwrap()
        };
        assert_eq!(rule("wait"), Some(CoalesceRule::new(["execution_id"])));
        assert_eq!(rule("status"), Some(CoalesceRule::new(["execution_id"])));
        assert_eq!(
            rule("read_exec_log"),
            Some(CoalesceRule::new(["execution_id", "stream"]))
        );
        for name in ["exec", "spawn", "terminate", "rollback_file"] {
            assert_eq!(rule(name), None, "{name}");
        }
    }

    #[test]
    fn builtin_tool_names_are_pinned_and_status_is_execute() {
        let specs = builtin_tool_specs();
        assert_eq!(
            specs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            [
                "exec",
                "read_exec_log",
                "spawn",
                "status",
                "wait",
                "terminate",
                "rollback_file"
            ]
        );
        assert!(specs
            .iter()
            .all(|s| s.kind() == Some(ToolProgressKind::Execute)));
        assert!(specs.iter().all(|s| !s.description.contains("cache")));
        assert!(specs
            .iter()
            .filter(|s| ["exec", "spawn", "status", "wait"].contains(&s.name.as_str()))
            .all(|s| s.input_schema["additionalProperties"] == json!(false)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_stops_foreground_command() {
        let root = tempfile::tempdir().unwrap();
        let started = root.path().join("started");
        let finished = root.path().join("finished");
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;
        let cancel = CancellationToken::new();
        let invocation = tokio::spawn({
            let toolset = toolset.clone();
            let cancel = cancel.clone();
            let command = format!(
                "sleep 30 & printf '%s\\n' \"$$\" \"$!\" > {}; wait; touch {}",
                started.display(),
                finished.display()
            );
            let working_dir = root.path().to_string_lossy().into_owned();
            async move {
                toolset
                    .invoke(
                        "exec",
                        json!({
                            "command": command,
                            "working_dir": working_dir
                        }),
                        cancel,
                    )
                    .await
            }
        });

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !tokio::fs::try_exists(&started)
                .await
                .expect("query started marker")
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("command should start");
        let pids = tokio::fs::read_to_string(&started).await.unwrap();
        assert_eq!(pids.lines().count(), 2, "shell and child must both start");
        cancel.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), invocation)
            .await
            .expect("cancelled invocation should finish")
            .expect("invocation task should not panic");

        assert!(matches!(result, Err(ToolInvokeError::Fatal(_))));
        for pid in pids.lines() {
            assert_process_stopped(pid.parse().unwrap());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !tokio::fs::try_exists(&finished)
                .await
                .expect("query finished marker"),
            "cancelled command continued running"
        );
        let _ = toolset.cleanup_log_dir().await;
    }

    #[cfg(unix)]
    fn assert_process_stopped(pid: i32) {
        // An orphaned descendant may briefly await init's reaper on Linux;
        // zombies are stopped and cannot perform further per-call work.
        #[cfg(target_os = "linux")]
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            assert_eq!(
                status.rsplit_once(')').unwrap().1.split_whitespace().next(),
                Some("Z")
            );
            return;
        }
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            -1,
            "process {pid} survived cancellation"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn completed_spawn_retains_its_background_process_after_cancel() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("background-finished");
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;
        let cancel = CancellationToken::new();
        toolset
            .invoke(
                "spawn",
                json!({
                    "command": format!("sleep 0.2; touch {}", marker.display()),
                    "working_dir": root.path(),
                }),
                cancel.clone(),
            )
            .await
            .unwrap();
        cancel.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !tokio::fs::try_exists(&marker).await.unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("completed spawn resource must survive token cancellation");
        let _ = toolset.cleanup_log_dir().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn invokes_exec_with_cli_root_without_sandbox_helper() {
        let root = tempfile::tempdir().unwrap();
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;

        let result = toolset
            .invoke(
                "exec",
                json!({
                    "command": "printf native-toolset",
                    "working_dir": root.path().to_string_lossy()
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_ne!(result.get("isError"), Some(&Value::Bool(true)));
        assert!(result.to_string().contains("native-toolset"));
        assert_eq!(
            observation(&result).working_directory,
            root.path().canonicalize().unwrap().to_string_lossy()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn observes_post_checkout_branch_and_async_completion() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-b", "main"]);
        git(
            root.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/bash-context.git",
            ],
        );
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;
        let checkout = toolset
            .invoke(
                "exec",
                json!({
                    "command": "git checkout -b feature",
                    "working_dir": root.path().to_string_lossy()
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let checkout_context = observation(&checkout);
        assert_eq!(checkout_context.branch(), Some("feature"));
        assert_eq!(
            checkout_context.primary_repository(),
            Some("github.com/acme/bash-context")
        );

        let spawned = toolset
            .invoke(
                "spawn",
                json!({
                    "command": "printf completed",
                    "working_dir": root.path().to_string_lossy()
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let execution_id = content_field(&spawned, "execution_id");
        let waited = toolset
            .invoke(
                "wait",
                json!({"execution_id": execution_id}),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(observation(&waited).branch(), Some("feature"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn env_list_and_legacy_map_reach_the_command() {
        let root = tempfile::tempdir().unwrap();
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;
        for env in [
            json!([{"name": "GREETING", "value": "a=b"}]),
            json!({"GREETING": "a=b"}),
        ] {
            let result = toolset
                .invoke(
                    "exec",
                    json!({
                        "command": "printf 'got:%s' \"$GREETING\"",
                        "working_dir": root.path(),
                        "env": env,
                    }),
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("got:a=b"), "{env}: {text}");
        }
    }

    #[tokio::test]
    async fn duplicate_or_invalid_env_names_are_recoverable() {
        let root = tempfile::tempdir().unwrap();
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;
        let bad = [
            json!([{"name": "A", "value": "1"}, {"name": "A", "value": "2"}]),
            json!([{"name": "A=B", "value": "1"}]),
            json!([{"name": "", "value": "1"}]),
        ];
        for tool in ["exec", "spawn"] {
            for env in &bad {
                let result = toolset
                    .invoke(
                        tool,
                        json!({"command": "true", "working_dir": root.path(), "env": env}),
                        CancellationToken::new(),
                    )
                    .await;
                assert!(
                    matches!(result, Err(ToolInvokeError::Recoverable(_))),
                    "{tool} {env}: {result:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn rejects_unknown_tool() {
        let root = tempfile::tempdir().unwrap();
        let toolset = test_toolset(
            vec![root.path().to_path_buf()],
            sandbox_config(false),
            false,
        )
        .await;
        let result = toolset
            .invoke("missing", json!({}), CancellationToken::new())
            .await;
        assert!(matches!(result, Err(ToolInvokeError::Recoverable(_))));
    }
}
