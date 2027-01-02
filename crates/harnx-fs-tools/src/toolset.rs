use crate::script_result::ResultStyle;
use crate::script_schema;
use crate::server::model_list::find_locations;
use crate::server::{
    location_args, EditFileParams, FindFilesParams, FsServer, InsertParams, ListDirectoryParams,
    ReReplaceParams, ReadFileParams, RollbackParams, SearchFilesParams, WriteAttachmentParams,
    WriteFileParams, GREP_DESCRIPTION,
};
use crate::tool_templates;
use async_trait::async_trait;
use harnx_tool_allow::ResolvedAllowlist;
use harnx_toolset::{
    ScriptOutput, ToolInvocation, ToolInvokeError, ToolProgressKind, ToolProgressLocation,
    ToolProgressPatch, ToolProgressStatus, ToolSpec, Toolset,
};
use rmcp::model::{CallToolResult, ErrorData, Tool};
use rmcp::schemars::JsonSchema;
use serde_json::{Map, Value};
use std::path::Path;
use tokio_util::sync::CancellationToken;

mod attachments;
pub use attachments::sandbox_create_attachment_spec;

tokio::task_local! {
    /// Native dispatch will finalize metadata and consume deferred result budgets.
    pub(crate) static NATIVE_DISPATCH: ();
}

/// Toolset exposing the filesystem tools (read, write, write_attachment,
/// create_attachment, edit, insert, re_replace, ls, grep, find, rollback_file) backed by [`FsServer`].
/// Wraps the shared handler logic so the same `*_impl` methods serve both the
/// toolset path and the `--mcp-stdio` back-compat path.
#[derive(Clone)]
pub struct FsToolset {
    server: FsServer,
}

impl FsToolset {
    /// Build a toolset bounded to an immutable resolved allowlist.
    pub fn new(allowlist: ResolvedAllowlist) -> Self {
        Self {
            server: FsServer::new(allowlist),
        }
    }

    /// Expose the private byte tools, only on sandbox pod servers.
    pub fn with_sandbox_transport(mut self) -> Self {
        self.server = self.server.with_sandbox_transport();
        self
    }
}

fn input_schema<T: JsonSchema + 'static>() -> Value {
    Tool::new("schema", "schema", Map::new())
        .with_input_schema::<T>()
        .schema_as_json_value()
}

/// Build a spec carrying only `call_template`. Filesystem tools omit
/// `result_template` so the client keeps its audience-aware renderer, which is
/// what surfaces the history diff blocks mutating tools append to their output.
fn spec<T: JsonSchema + 'static>(
    name: &str,
    description: &str,
    read_only_hint: bool,
    call_template: &str,
) -> ToolSpec {
    // Determine kind based on tool name
    let kind = match name {
        "read" | "ls" | "read_bytes" => Some(ToolProgressKind::Read),
        "write" | "write_attachment" | "create_attachment" | "write_bytes" | "edit" | "insert"
        | "re_replace" | "rollback_file" => Some(ToolProgressKind::Edit),
        "grep" | "find" => Some(ToolProgressKind::Search),
        _ => None,
    };

    let spec = ToolSpec {
        cancellation_guarantee: Default::default(),
        name: name.to_string(),
        description: description.to_string(),
        input_schema: input_schema::<T>(),
        idempotent_hint: false,
        read_only_hint,
        timeout_secs: None,
        meta: None,
    }
    .with_call_template(call_template);

    match kind {
        Some(k) => spec.with_kind(k),
        None => spec,
    }
}

fn map_result(result: Result<CallToolResult, ErrorData>) -> Result<Value, ToolInvokeError> {
    match result {
        Ok(result) => harnx_toolset_server::call_tool_result_to_value(result).map_err(|err| {
            ToolInvokeError::Fatal(format!("failed to serialize tool result: {err}"))
        }),
        Err(err) => Err(ToolInvokeError::Recoverable(err.message.to_string())),
    }
}

fn progress_patch(server: &FsServer, tool: &str, args: &Value) -> Option<ToolProgressPatch> {
    let location = server.progress_location_for_args(tool, args)?;
    let path = location.display();
    let (title, kind) = match tool {
        "read" => (format!("Reading {path}"), ToolProgressKind::Read),
        "edit" => (format!("Editing {path}"), ToolProgressKind::Edit),
        "write_attachment" => (
            format!("Writing attachment to {path}"),
            ToolProgressKind::Edit,
        ),
        "create_attachment" => (format!("Attaching {path}"), ToolProgressKind::Edit),
        "write_bytes" => (format!("Writing bytes to {path}"), ToolProgressKind::Edit),
        "read_bytes" => (format!("Reading bytes of {path}"), ToolProgressKind::Read),
        "grep" => (
            format!(
                "Searching for {:?} in {path}",
                args.get("pattern")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
            ToolProgressKind::Search,
        ),
        "find" => (
            format!(
                "Finding {:?} in {path}",
                args.get("pattern")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
            ToolProgressKind::Search,
        ),
        _ => return None,
    };
    Some(ToolProgressPatch {
        title: Some(title),
        status: Some(ToolProgressStatus::InProgress),
        kind: Some(kind),
        locations: Some(vec![ToolProgressLocation {
            path: location,
            line: None,
        }]),
        ..Default::default()
    })
}

fn discovered_locations(
    server: &FsServer,
    tool: &str,
    args: &Value,
    result: &CallToolResult,
) -> Option<ToolProgressPatch> {
    // Checked first because serializing a `read_bytes` reply would copy the file.
    if !matches!(tool, "find" | "grep") {
        return None;
    }
    let root = server.progress_location_for_args(tool, args)?;
    let value = serde_json::to_value(result).ok()?;
    if value.get("isError").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    // A script-style result's first text block is the user summary and its
    // paths carry the script's own prefix, so neither can be parsed for
    // locations.
    if value.get("structuredContent").is_some() {
        return None;
    }
    let text = value
        .get("content")?
        .as_array()?
        .first()?
        .get("text")?
        .as_str()?;
    let locations = match tool {
        "find" => find_locations(&root, text),
        "grep" => grep_locations(&root, text),
        _ => return None,
    };
    Some(ToolProgressPatch {
        locations: Some(locations),
        ..Default::default()
    })
}

fn grep_locations(root: &Path, text: &str) -> Vec<ToolProgressLocation> {
    let mut locations = std::collections::BTreeMap::new();
    let base = root.parent().filter(|_| root.is_file()).unwrap_or(root);
    for line in text.lines() {
        let Some((path, remainder)) = line.split_once(':') else {
            continue;
        };
        let Some((line_number, _)) = remainder.split_once(':') else {
            continue;
        };
        let Ok(line_number) = line_number.parse::<u32>() else {
            continue;
        };
        locations.entry(base.join(path)).or_insert(line_number);
    }
    locations
        .into_iter()
        .map(|(path, line)| ToolProgressLocation {
            path,
            line: Some(line),
        })
        .collect()
}

/// Canonical specifications for the filesystem tools every fs server runs
/// itself. The Kubernetes gateway forwards these to pods.
pub fn builtin_tool_specs() -> Vec<ToolSpec> {
    vec![
        spec::<ReadFileParams>(
            "read",
            "Read text with line pagination, regex filtering and output limits, or view local images (PNG/JPEG/GIF/WebP, up to 5 MiB). Use view=outline to discover sections, symbols or JSON/YAML structure and select to read one. Prefer this tool over shell cat/sed/head/tail.",
            true,
            tool_templates::READ_CALL,
        )
        .with_script_output(ScriptOutput {
            stdout: Some("text".to_string()),
            stderr: Some("notes".to_string()),
            summary: Some(
                "file text, like cat; --line-numbers adds `N: ` prefixes".to_string(),
            ),
            ..Default::default()
        })
        .with_output_schema(script_schema::read_schema()),
        script_schema::write_tool(spec::<WriteFileParams>("write", "Write or create a file, replacing its contents. To copy attachment bytes (including binary), use write_attachment.", false, tool_templates::WRITE_CALL)),
        script_schema::write_attachment_tool(spec::<WriteAttachmentParams>("write_attachment", "Copy exact bytes from a cid:media: attachment, or rendered Markdown from a cid:plan: URL, to a file. Creates or overwrites destination. No text decoding.", false, tool_templates::WRITE_ATTACHMENT_CALL)),
        script_schema::write_tool(spec::<EditFileParams>("edit", "Replace exact text within an existing file.", false, tool_templates::EDIT_CALL)),
        script_schema::write_tool(spec::<InsertParams>("insert", "Insert text into a file at a specific line position.      insert_line: 0 prepends before line 1; insert_line: N inserts after line N; omit insert_line (or set N = total lines) to append to the end of the file. Optional column (1-indexed byte offset within      the line, default 1 = start of line) for mid-line insertion.      For exact-text replacement use edit; for regex replacement use re_replace.", false, tool_templates::INSERT_CALL)),
        script_schema::write_tool(spec::<ReReplaceParams>("re_replace", "Replace text in a file using a regular expression.      Uses fancy_regex syntax (supports lookahead/lookbehind).      Use $0 for the full match, $1/$2 etc. for capture groups in replacement.      Errors if pattern matches nothing. If pattern matches more than once,      set replace_all=true; otherwise only the first match is replaced.      For exact-text replacement use edit instead.", false, tool_templates::RE_REPLACE_CALL)),
        spec::<ListDirectoryParams>("ls", "List directory contents, optionally recursively. Prefer this tool over running bash ls.", true, tool_templates::LS_CALL)
        .with_script_output(script_schema::list_output("entries", "one entry per line, like ls -1"))
        .with_output_schema(script_schema::ls_schema()),
        spec::<SearchFilesParams>("grep", GREP_DESCRIPTION, true, tool_templates::GREP_CALL)
        .with_script_output(ScriptOutput {
            stdout: Some("matches".to_string()),
            row: Some("{path}:{line}:{text}".to_string()),
            stderr: Some("notes".to_string()),
            exit_code: Some("exit_code".to_string()),
            error_exit_code: Some(2),
            summary: Some("path:line:text per line, with paths usable as --path. --mode ranked selects one best match per file. Exit 1 when nothing matched, or 2 on error.".to_string()),
            ..Default::default()
        })
        .with_output_schema(script_schema::grep_schema()),
        spec::<FindFilesParams>("find", "Find files by glob pattern. Prefer this tool over running bash find.", true, tool_templates::FIND_CALL)
        .with_script_output(script_schema::list_output("paths", "one path per line, usable as --path, like find"))
        .with_output_schema(script_schema::find_schema()),
        spec::<RollbackParams>("rollback_file", crate::server::ROLLBACK_FILE_DESCRIPTION, false, tool_templates::ROLLBACK_FILE_CALL),
    ]
}

#[async_trait]
impl Toolset for FsToolset {
    fn name(&self) -> &str {
        "fs"
    }

    fn default_mcp_http_port(&self) -> u16 {
        3003
    }

    fn tools(&self) -> Vec<ToolSpec> {
        let mut tools = builtin_tool_specs();
        if self.server.sandbox_transport_enabled() {
            tools.extend(attachments::sandbox_transport_specs());
        } else {
            tools.push(attachments::create_attachment_spec());
        }
        tools
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        let result = self
            .server
            .invoke_tool_value_presented(tool, args, ResultStyle::Model, &cancel)
            .await;
        map_result(result)
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        if let Some(patch) = progress_patch(&self.server, &invocation.tool, &invocation.args) {
            invocation.context.progress.update(patch);
        }
        let location_args = location_args(&invocation.args);
        let style = if invocation.context.wants_structured_result() {
            ResultStyle::Script
        } else {
            ResultStyle::Model
        };
        // The session comes only from the trusted invocation context, never
        // from arguments, so each call gets its own clone of the server.
        let server = self
            .server
            .clone()
            .with_invoking_session(invocation.context.invoking_session.as_ref());
        let result = NATIVE_DISPATCH
            .scope(
                (),
                server.invoke_tool_value_presented(
                    &invocation.tool,
                    invocation.args,
                    style,
                    &invocation.cancel,
                ),
            )
            .await;
        let deferred_find = style == ResultStyle::Model
            && invocation.tool == "find"
            && crate::server::model_list::defer_find(&self.server, &location_args);
        if !deferred_find {
            if let Ok(result) = &result {
                if let Some(patch) =
                    discovered_locations(&self.server, &invocation.tool, &location_args, result)
                {
                    invocation.context.progress.update(patch);
                }
            }
        }
        map_result(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;
    use uuid::Uuid;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("harnx-fs-toolset-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed with {status}");
    }

    fn assert_success_shape(result: &Value) {
        assert!(result.get("content").and_then(Value::as_array).is_some());
        assert_ne!(result.get("isError"), Some(&Value::Bool(true)));
    }

    async fn invoke(toolset: &FsToolset, tool: &str, args: Value) -> Value {
        let result = toolset
            .invoke(tool, args, CancellationToken::new())
            .await
            .unwrap();
        assert_success_shape(&result);
        assert!(result
            .get("_meta")
            .and_then(|meta| meta.get(harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE))
            .is_some());
        result
    }

    async fn invoke_content_tools(toolset: &FsToolset, file_arg: &str, root_arg: &str) {
        invoke(
            toolset,
            "write",
            json!({"path": file_arg, "content": "one\n"}),
        )
        .await;
        invoke(toolset, "read", json!({"path": file_arg})).await;
        invoke(
            toolset,
            "edit",
            json!({"path": file_arg, "old_text": "one", "new_text": "two"}),
        )
        .await;
        invoke(
            toolset,
            "insert",
            json!({"path": file_arg, "insert_text": "three\n"}),
        )
        .await;
        invoke(
            toolset,
            "re_replace",
            json!({"path": file_arg, "pattern": "two", "replacement": "TWO"}),
        )
        .await;
        invoke(toolset, "ls", json!({"path": root_arg})).await;
        invoke(toolset, "grep", json!({"pattern": "TWO", "path": root_arg})).await;
        invoke(
            toolset,
            "find",
            json!({"pattern": "**/*.txt", "path": root_arg}),
        )
        .await;
    }

    async fn invoke_rollback(toolset: &FsToolset, file: &Path, root_arg: &str) {
        let before = toolset
            .server
            .snapshot_before(file, "before rollback test")
            .await;
        std::fs::write(file, "changed outside tool\n").unwrap();
        let diff = toolset
            .server
            .snapshot_after_diff(file, before, "after rollback test")
            .await
            .unwrap();
        let commit_id = diff
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("commit "))
            .unwrap();
        invoke(
            toolset,
            "rollback_file",
            json!({"commit_id": commit_id, "repo_path": root_arg}),
        )
        .await;
    }

    fn assert_tool_specs(toolset: &FsToolset) {
        let tools = toolset.tools();
        assert_eq!(tools.len(), 11);
        for tool in tools {
            assert_eq!(
                tool.read_only_hint,
                matches!(tool.name.as_str(), "read" | "ls" | "grep" | "find")
            );
            assert_eq!(tool.input_schema.get("type"), Some(&json!("object")));
        }
    }

    #[tokio::test]
    async fn invokes_all_fs_tools() {
        let root = TestDir::new();
        git(&root.0, &["init"]);
        git(&root.0, &["config", "user.name", "harnx test"]);
        git(&root.0, &["config", "user.email", "harnx@example.com"]);
        let root_path = root.0.canonicalize().unwrap();
        let file = root_path.join("sample.txt");
        let file_arg = file.to_string_lossy().into_owned();
        let root_arg = root_path.to_string_lossy().into_owned();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_rwx(root_path);
        let toolset = FsToolset::new(allowlist);

        invoke_content_tools(&toolset, &file_arg, &root_arg).await;
        invoke_rollback(&toolset, &file, &root_arg).await;
        assert_tool_specs(&toolset);
    }

    #[derive(Default)]
    struct RecordingProgress(std::sync::Mutex<Vec<ToolProgressPatch>>);

    impl harnx_toolset::ToolProgress for RecordingProgress {
        fn update(&self, patch: ToolProgressPatch) {
            self.0.lock().unwrap().push(patch);
        }
    }

    async fn invoke_with_progress(
        toolset: &FsToolset,
        recorder: &std::sync::Arc<RecordingProgress>,
        tool: &str,
        args: Value,
    ) {
        let result = toolset
            .invoke_with_context(ToolInvocation {
                tool: tool.to_string(),
                args,
                context: harnx_toolset::ToolInvocationContext {
                    progress: harnx_toolset::ToolProgressHandle::new(recorder.clone()),
                    ..Default::default()
                },
                cancel: CancellationToken::new(),
            })
            .await
            .unwrap();
        assert_success_shape(&result);
    }

    #[tokio::test]
    async fn ranked_grep_reports_direct_file_location_and_honors_cancellation() {
        let root = TestDir::new();
        let dir = root.0.canonicalize().unwrap();
        let file = dir.join("notes.md");
        std::fs::write(&file, "# Examples\nnew caller\n").unwrap();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_read(dir);
        let tools = FsToolset::new(allowlist);
        let recorder = Arc::new(RecordingProgress::default());
        let args = json!({"path":file,"pattern":"caller","mode":"ranked"});
        invoke_with_progress(&tools, &recorder, "grep", args.clone()).await;
        let location = recorder
            .0
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .locations
            .as_ref()
            .unwrap()[0]
            .clone();
        assert_eq!(location.path, file);
        assert_eq!(location.line, Some(2));
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let error = tools.invoke("grep", args, cancelled).await.unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }

    #[tokio::test]
    async fn native_read_search_find_and_edit_emit_resolved_progress() {
        let root = TestDir::new();
        let root_path = root.0.canonicalize().unwrap();
        let file = root_path.join("sample.txt");
        std::fs::write(&file, "one\n").unwrap();
        let file_arg = file.to_string_lossy().into_owned();
        let root_arg = root_path.to_string_lossy().into_owned();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_rwx(root_path);
        let toolset = FsToolset::new(allowlist);
        let recorder = std::sync::Arc::new(RecordingProgress::default());

        invoke_with_progress(
            &toolset,
            &recorder,
            "read",
            json!({"path": file_arg.clone()}),
        )
        .await;
        invoke_with_progress(
            &toolset,
            &recorder,
            "grep",
            json!({"pattern": "one", "path": root_arg.clone()}),
        )
        .await;
        invoke_with_progress(
            &toolset,
            &recorder,
            "find",
            json!({"pattern": "**/*.txt", "path": root_arg}),
        )
        .await;
        invoke_with_progress(
            &toolset,
            &recorder,
            "edit",
            json!({"path": file_arg, "old_text": "one", "new_text": "two"}),
        )
        .await;

        let patches = recorder.0.lock().unwrap();
        assert_eq!(patches.len(), 6);
        assert_eq!(patches[0].kind, Some(ToolProgressKind::Read));
        assert_eq!(patches[1].kind, Some(ToolProgressKind::Search));
        assert_eq!(patches[3].kind, Some(ToolProgressKind::Search));
        assert_eq!(patches[5].kind, Some(ToolProgressKind::Edit));
        assert_eq!(patches[2].locations.as_ref().unwrap()[0].line, Some(1));
        let reported_path = &patches[4].locations.as_ref().unwrap()[0].path;
        assert_eq!(
            reported_path.canonicalize().unwrap(),
            file.canonicalize().unwrap()
        );
        assert!([0, 1, 3, 5].into_iter().all(|index| {
            patches[index].status == Some(ToolProgressStatus::InProgress)
                && patches[index].locations.as_ref().is_some_and(|locations| {
                    locations.len() == 1 && locations[0].path.is_absolute()
                })
        }));
    }

    #[test]
    fn ls_find_grep_specs_declare_script_output() {
        let specs = builtin_tool_specs();
        let output = |name: &str| {
            specs
                .iter()
                .find(|spec| spec.name == name)
                .and_then(|spec| spec.script_output())
                .unwrap()
        };
        assert_eq!(output("ls").stdout.as_deref(), Some("entries"));
        assert_eq!(output("find").stdout.as_deref(), Some("paths"));
        let grep = output("grep");
        assert_eq!(grep.stdout.as_deref(), Some("matches"));
        assert_eq!(grep.row.as_deref(), Some("{path}:{line}:{text}"));
        assert_eq!(grep.exit_code.as_deref(), Some("exit_code"));
        assert_eq!(grep.error_exit_code, Some(2));
        for name in ["ls", "find", "grep"] {
            assert_eq!(output(name).stderr.as_deref(), Some("notes"));
            assert!(output(name).summary.is_some());
        }
    }

    #[test]
    fn read_spec_declares_script_output() {
        let spec = builtin_tool_specs()
            .into_iter()
            .find(|spec| spec.name == "read")
            .unwrap();
        let output = spec.script_output().unwrap();
        assert_eq!(output.stdout.as_deref(), Some("text"));
        assert_eq!(output.stderr.as_deref(), Some("notes"));
        assert!(output.summary.is_some());
        let others = builtin_tool_specs()
            .into_iter()
            .filter(|spec| {
                !["read", "ls", "find", "grep"].contains(&spec.name.as_str())
                    && spec.script_output().is_some()
            })
            .map(|spec| spec.name)
            .collect::<Vec<_>>();
        assert_eq!(
            others,
            ["write", "write_attachment", "edit", "insert", "re_replace"]
        );
    }

    #[tokio::test]
    async fn structured_result_capability_selects_script_style() {
        let root = TestDir::new();
        let root_path = root.0.canonicalize().unwrap();
        let file = root_path.join("s.txt");
        std::fs::write(&file, "a\nb\n").unwrap();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_rwx(root_path);
        let toolset = FsToolset::new(allowlist);
        let call = |wants: bool| {
            let mut context = harnx_toolset::ToolInvocationContext::default();
            if wants {
                context
                    .capabilities
                    .insert(harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string());
            }
            ToolInvocation {
                tool: "read".to_string(),
                args: json!({"path": file.to_string_lossy()}),
                context,
                cancel: CancellationToken::new(),
            }
        };
        let script = toolset.invoke_with_context(call(true)).await.unwrap();
        assert_eq!(script["structuredContent"]["text"], "a\nb\n");
        let model = toolset.invoke_with_context(call(false)).await.unwrap();
        assert!(model.get("structuredContent").is_none());
        assert_eq!(model["content"][0]["text"], "1: a\n2: b");
    }

    #[tokio::test]
    async fn script_style_find_does_not_report_its_summary_as_a_location() {
        let root = TestDir::new();
        let root_path = root.0.canonicalize().unwrap();
        std::fs::write(root_path.join("a.txt"), "x\n").unwrap();
        std::fs::write(root_path.join("b.txt"), "x\n").unwrap();
        let root_arg = root_path.to_string_lossy().into_owned();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_read(root_path);
        let toolset = FsToolset::new(allowlist);
        let recorder = std::sync::Arc::new(RecordingProgress::default());
        let mut context = harnx_toolset::ToolInvocationContext {
            progress: harnx_toolset::ToolProgressHandle::new(recorder.clone()),
            ..Default::default()
        };
        context
            .capabilities
            .insert(harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string());
        let result = toolset
            .invoke_with_context(ToolInvocation {
                tool: "find".to_string(),
                args: json!({"pattern": "*.txt", "path": root_arg}),
                context,
                cancel: CancellationToken::new(),
            })
            .await
            .unwrap();
        assert_eq!(
            result["structuredContent"]["paths"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let patches = recorder.0.lock().unwrap();
        assert!(patches.iter().all(|patch| {
            patch.locations.as_ref().is_none_or(|locations| {
                locations
                    .iter()
                    .all(|location| !location.path.to_string_lossy().contains("Found"))
            })
        }));
    }

    #[tokio::test]
    async fn zero_match_find_clears_locations_without_emitting_result_text_as_a_path() {
        let root = TestDir::new();
        let root_path = root.0.canonicalize().unwrap();
        let root_arg = root_path.to_string_lossy().into_owned();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_read(root_path);
        let toolset = FsToolset::new(allowlist);
        let recorder = std::sync::Arc::new(RecordingProgress::default());

        invoke_with_progress(
            &toolset,
            &recorder,
            "find",
            json!({"pattern": "**/*.missing", "path": root_arg}),
        )
        .await;

        let patches = recorder.0.lock().unwrap();
        assert_eq!(patches.len(), 2);
        assert_eq!(patches[1].locations, Some(Vec::new()));
        assert!(patches.iter().all(|patch| {
            patch.locations.as_ref().is_none_or(|locations| {
                locations
                    .iter()
                    .all(|location| !location.path.to_string_lossy().contains("No files found"))
            })
        }));
    }

    #[test]
    fn all_fs_tools_declare_correct_kind() {
        let specs = builtin_tool_specs();
        let spec_map: std::collections::HashMap<_, _> =
            specs.iter().map(|s| (s.name.as_str(), s)).collect();

        // Read tools
        assert_eq!(
            spec_map.get("read").unwrap().kind(),
            Some(ToolProgressKind::Read),
            "'read' should have Read kind"
        );
        assert_eq!(
            spec_map.get("ls").unwrap().kind(),
            Some(ToolProgressKind::Read),
            "'ls' should have Read kind"
        );

        // Edit tools
        assert_eq!(
            spec_map.get("write").unwrap().kind(),
            Some(ToolProgressKind::Edit),
            "'write' should have Edit kind"
        );
        assert_eq!(
            spec_map.get("edit").unwrap().kind(),
            Some(ToolProgressKind::Edit),
            "'edit' should have Edit kind"
        );
        assert_eq!(
            spec_map.get("insert").unwrap().kind(),
            Some(ToolProgressKind::Edit),
            "'insert' should have Edit kind"
        );
        assert_eq!(
            spec_map.get("re_replace").unwrap().kind(),
            Some(ToolProgressKind::Edit),
            "'re_replace' should have Edit kind"
        );
        assert_eq!(
            spec_map.get("rollback_file").unwrap().kind(),
            Some(ToolProgressKind::Edit),
            "'rollback_file' should have Edit kind"
        );

        // Search tools
        assert_eq!(
            spec_map.get("grep").unwrap().kind(),
            Some(ToolProgressKind::Search),
            "'grep' should have Search kind"
        );
        assert_eq!(
            spec_map.get("find").unwrap().kind(),
            Some(ToolProgressKind::Search),
            "'find' should have Search kind"
        );
    }
}
