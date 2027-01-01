//! The fields of each mapped tool's script-style result, for `help <tool>`.

use harnx_toolset::{output_field, output_nullable_field};
use harnx_toolset::{ScriptOutput, ToolSpec};
use serde_json::{json, Value};

/// `ls` and `find` print one item per line and report cut-off output as notes.
pub(crate) fn list_output(stdout: &str, summary: &str) -> ScriptOutput {
    ScriptOutput {
        stdout: Some(stdout.to_string()),
        stderr: Some("notes".to_string()),
        summary: Some(summary.to_string()),
        ..Default::default()
    }
}

/// `write`, `edit`, `insert` and `re_replace` print the confirmation line and
/// report the change on stderr.
fn write_output() -> ScriptOutput {
    ScriptOutput {
        stdout: Some("message".to_string()),
        stderr_after: Some("diff".to_string()),
        summary: Some("a confirmation line; the change is reported on stderr".to_string()),
        ..Default::default()
    }
}

/// A write tool's spec with its shell form and result fields.
pub(crate) fn write_tool(spec: ToolSpec) -> ToolSpec {
    spec.with_script_output(write_output())
        .with_output_schema(write_schema())
}

/// `write_attachment` takes no `diff` option, so it always reports a summary.
pub(crate) fn write_attachment_tool(spec: ToolSpec) -> ToolSpec {
    spec.with_script_output(write_output())
        .with_output_schema(schema_with_diff(
            "a one-line summary of the change; absent when nothing changed or the file is not in a git repository",
        ))
}

/// `create_attachment` prints the same confirmation line as the attachment
/// server's own create tool.
pub(crate) fn create_attachment_tool(spec: ToolSpec) -> ToolSpec {
    spec.with_script_output(ScriptOutput {
        stdout: Some("message".to_string()),
        summary: Some("a confirmation line with the cid: URL".to_string()),
        ..Default::default()
    })
    .with_output_schema(json!({
        "type": "object",
        "properties": {
            "message": output_field("string", "the confirmation line with the cid: URL"),
            "url": output_field("string", "the cid: URL of the stored file"),
            "mime_type": output_field("string", "the MIME type stored with it"),
            "size": output_field("integer", "the file size in bytes"),
        }
    }))
}

fn write_schema() -> Value {
    schema_with_diff("the change at the requested --diff level; absent when nothing changed or the file is not in a git repository")
}

fn schema_with_diff(diff: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "message": output_field("string", "the confirmation line"),
            "diff": output_field("string", diff),
        }
    })
}

fn list_of(kind: &str, description: &str) -> Value {
    json!({ "type": "array", "items": { "type": kind }, "description": description })
}

pub(crate) fn read_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "text": output_field("string", "the selected file text"),
            "notes": list_of("string", "what was cut off and how to continue"),
            "path": output_field("string", "the file that was read"),
            "total_lines": output_field("integer", "lines in the whole file"),
            "start_line": output_field("integer", "first line returned, 1-based"),
            "end_line": output_field("integer", "last line returned"),
            "language": output_field("string", "structural grammar used by an outline"),
            "snapshot": output_field("string", "content and extraction version hash"),
            "parse_complete": output_field("boolean", "whether syntax parsing and indexing completed; not semantic completeness"),
            "complete": output_field("boolean", "whether this structural result is complete without omitted entries or bytes"),
            "entries": list_of("object", "outline entries: id, name, qualified, kind, signature, depth, start/end_line, start/end_byte (end byte exclusive)"),
            "total_entries": output_field("integer", "total indexed entries before depth and output limits"),
            "omitted_entries": output_field("integer", "indexed entries outside this outline page, including depth exclusions"),
            "next_offset": output_nullable_field("integer", "next outline entry offset, or null at end"),
            "cache_hit": output_field("boolean", "whether an outline reused the in-process content index"),
            "selected_id": output_field("string", "snapshot-bound identifier for the selected unit"),
            "next_byte_offset": output_nullable_field("integer", "continue with select and byte_offset; null at end"),
        }
    })
}

pub(crate) fn ls_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "entries": list_of("string", "directory entries, one per item"),
            "notes": list_of("string", "what was cut off"),
        }
    })
}

pub(crate) fn find_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "paths": list_of("string", "matching paths, usable as --path"),
            "notes": list_of("string", "what was cut off"),
        }
    })
}

pub(crate) fn grep_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "matches": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "path": output_field("string", "the file, usable as --path"),
                        "line": output_field("integer", "the 1-based source line number"),
                        "text": output_field("string", "the source line"),
                        "context": output_field("boolean", "true for a context line"),
                        "group": { "type": "string", "enum": ["code", "docs", "tests"] },
                        "symbol": output_field("string", "enclosing symbol or heading when available"),
                    },
                },
                "description": "rows with path, line, text and context (true for a context line). Ranked matches add group (code, docs or tests) and symbol (enclosing symbol or heading) when available.",
            },
            "notes": list_of("string", "result limits, omitted matches or context"),
            "exit_code": output_field("integer", "0 when something matched, even at a zero limit, or 1 when nothing did"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FsToolset;
    use harnx_tool_allow::ResolvedAllowlist;
    use harnx_toolset::{ToolInvocation, ToolInvocationContext, Toolset};
    use tokio_util::sync::CancellationToken;

    fn tool_specs() -> Vec<ToolSpec> {
        FsToolset::new(ResolvedAllowlist::new()).tools()
    }

    fn declared(name: &str) -> Value {
        tool_specs()
            .into_iter()
            .find(|spec| spec.name == name)
            .and_then(|spec| spec.output_schema().cloned())
            .unwrap_or_else(|| panic!("{name} declares no output schema"))
    }

    fn property_names(schema: &Value) -> Vec<String> {
        schema["properties"]
            .as_object()
            .expect("schema has properties")
            .keys()
            .cloned()
            .collect()
    }

    #[test]
    fn mapped_tools_declare_their_fields() {
        for spec in tool_specs() {
            let Some(output) = spec.script_output() else {
                assert!(spec.output_schema().is_none(), "{}", spec.name);
                continue;
            };
            let names = property_names(&declared(&spec.name));
            for named in [
                &output.stdout,
                &output.stderr,
                &output.stderr_after,
                &output.exit_code,
            ]
            .into_iter()
            .flatten()
            {
                assert!(names.contains(named), "{} lacks {named}", spec.name);
            }
        }
    }

    async fn script_fields(toolset: &FsToolset, tool: &str, args: Value) -> Vec<String> {
        let mut context = ToolInvocationContext::default();
        context
            .capabilities
            .insert(harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string());
        let result = toolset
            .invoke_with_context(ToolInvocation {
                tool: tool.to_string(),
                args,
                context,
                cancel: CancellationToken::new(),
            })
            .await
            .unwrap();
        result["structuredContent"]
            .as_object()
            .unwrap_or_else(|| panic!("{tool} returned no structured content"))
            .keys()
            .cloned()
            .collect()
    }

    struct FixedAttachment(Vec<u8>);

    #[async_trait::async_trait]
    impl crate::AttachmentResolver for FixedAttachment {
        async fn resolve(
            &self,
            _url: &str,
            _max_bytes: usize,
        ) -> Result<Vec<u8>, crate::AttachmentResolveError> {
            Ok(self.0.clone())
        }
    }

    #[tokio::test]
    async fn script_result_fields_match_the_declared_schema() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        std::fs::write(root_path.join("a.txt"), "one\ntwo\n").unwrap();
        // In a repository the write tools report a `diff` field too.
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "harnx test"],
            &["config", "user.email", "harnx@example.com"],
            &["add", "a.txt"],
            &["commit", "-q", "-m", "init"],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&root_path)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let dir = root_path.to_string_lossy().into_owned();
        let file = root_path.join("a.txt").to_string_lossy().into_owned();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_rwx(root_path.clone());
        let toolset = FsToolset::new(allowlist)
            .with_attachment_resolver(std::sync::Arc::new(FixedAttachment(b"bytes\n".to_vec())));
        let attachment_target = root_path.join("copy.txt").to_string_lossy().into_owned();
        let calls = [
            ("read", json!({"path": file})),
            ("ls", json!({"path": dir})),
            ("find", json!({"pattern": "*.txt", "path": dir})),
            ("grep", json!({"pattern": "one", "path": dir, "context": 1})),
            ("write", json!({"path": file, "content": "one\n"})),
            (
                "write_attachment",
                json!({"path": attachment_target, "url": format!("cid:media:_temp/abcdef/{}", "a".repeat(64))}),
            ),
            (
                "edit",
                json!({"path": file, "old_text": "one", "new_text": "1"}),
            ),
            ("insert", json!({"path": file, "insert_text": "top\n"})),
            (
                "re_replace",
                json!({"path": file, "pattern": "1", "replacement": "one"}),
            ),
        ];
        for (tool, args) in calls {
            let allowed = property_names(&declared(tool));
            for key in script_fields(&toolset, tool, args).await {
                assert!(allowed.contains(&key), "{tool} emits undeclared {key}");
            }
        }
    }
}
