// SPDX-License-Identifier: MIT OR Apache-2.0

//! Arguments and advertised specs for the `reviews` tools.

use harnx_toolset::{CancellationGuarantee, ToolProgressKind, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};

/// Each call may compare a pushed head against GitHub before it answers.
const TOOL_TIMEOUT_SECS: u64 = 60;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkArgs {
    pub repo: String,
    pub head: String,
    #[serde(default)]
    pub base: Option<String>,
}

/// Identifies one submitted comment thread and the versions the caller last read.
#[derive(Deserialize)]
pub(super) struct ThreadArgs {
    pub repo_id: u64,
    pub head_sha: String,
    pub comment_id: String,
    pub generation: String,
    pub version: u64,
}

#[derive(Deserialize)]
pub(super) struct ReplyArgs {
    #[serde(flatten)]
    pub thread: ThreadArgs,
    pub body: String,
}

#[derive(Deserialize)]
pub(super) struct ResolveArgs {
    #[serde(flatten)]
    pub thread: ThreadArgs,
    #[serde(default = "completed_default")]
    pub completed: bool,
}

fn completed_default() -> bool {
    true
}

pub(super) fn all() -> Vec<ToolSpec> {
    vec![
        spec(
            "link",
            "Open the shared review page for a pushed branch or commit and link it to this session. \
             When the user submits the review, its comments arrive in this session as a new message. \
             Returns the URL to give the user plus the repo, head_sha and generation that reply and resolve take.",
            json!({
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "pattern": "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", "description": "GitHub owner/name"},
                    "head": {"type": "string", "minLength": 1, "maxLength": 255, "description": "Pushed branch, tag or commit to review"},
                    "base": {"type": "string", "minLength": 1, "maxLength": 255, "description": "Base branch or commit; defaults to the repository's default branch"}
                },
                "required": ["repo", "head"],
                "additionalProperties": false
            }),
            true,
        ),
        spec(
            "reply",
            "Reply to a submitted review comment. Pass the comment's current version; returns the thread's new version.",
            thread_schema(
                "body",
                json!({"type": "string", "minLength": 1, "maxLength": 16384, "description": "Markdown reply"}),
                true,
            ),
            false,
        ),
        spec(
            "resolve",
            "Mark a submitted review comment resolved (or reopen it with completed=false). Pass the comment's current version, for example the one reply returned.",
            thread_schema(
                "completed",
                json!({"type": "boolean", "default": true}),
                false,
            ),
            true,
        ),
    ]
}

fn thread_schema(field: &str, schema: Value, required: bool) -> Value {
    let mut required_fields = vec!["repo_id", "head_sha", "comment_id", "generation", "version"];
    if required {
        required_fields.push(field);
    }
    let mut properties = json!({
        "repo_id": {"type": "integer", "minimum": 1},
        "head_sha": {"type": "string", "pattern": "^[0-9a-fA-F]{40}$"},
        "comment_id": {"type": "string", "minLength": 1, "maxLength": 128},
        "generation": {"type": "string", "minLength": 1, "maxLength": 128},
        "version": {"type": "integer", "minimum": 1}
    });
    properties[field] = schema;
    json!({
        "type": "object",
        "properties": properties,
        "required": required_fields,
        "additionalProperties": false
    })
}

fn spec(name: &str, description: &str, input_schema: Value, idempotent: bool) -> ToolSpec {
    ToolSpec {
        cancellation_guarantee: CancellationGuarantee::HardOnDrop,
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema,
        idempotent_hint: idempotent,
        read_only_hint: false,
        timeout_secs: Some(TOOL_TIMEOUT_SECS),
        meta: None,
    }
    .with_kind(ToolProgressKind::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_completes_unless_told_otherwise() {
        let args = json!({
            "repo_id": 1,
            "head_sha": "a".repeat(40),
            "generation": "g",
            "comment_id": "c",
            "version": 1,
        });
        let args: ResolveArgs = serde_json::from_value(args).unwrap();
        assert!(args.completed && completed_default());
    }
}
