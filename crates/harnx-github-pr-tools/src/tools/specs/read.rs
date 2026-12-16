// SPDX-License-Identifier: MIT OR Apache-2.0

//! Arguments and specs for the read-only pull request tools.

use super::{spec, target_properties, targeted, Targeted};
use crate::{
    pr_ref::PrArgs,
    tools::output::{DEFAULT_OUTPUT_BYTES, MAX_OUTPUT_BYTES, MIN_OUTPUT_BYTES},
};
use harnx_toolset::{ToolProgressKind, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};

pub const GET: &str = "get_pull_request";
pub const FILES: &str = "list_pull_request_files";
pub const DIFF: &str = "get_pull_request_diff";
pub const CHECKS: &str = "get_pull_request_checks";
pub const COMMENTS: &str = "list_pull_request_comments";

/// Paths `get_pull_request_diff` accepts in one call.
pub(crate) const MAX_DIFF_PATHS: usize = 100;

/// `get_pull_request` and `list_pull_request_files`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct ReadArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub max_output_bytes: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct DiffArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub max_output_bytes: Option<u64>,
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct ChecksArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub max_output_bytes: Option<u64>,
    #[serde(rename = "ref")]
    pub git_ref: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct CommentsArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub max_output_bytes: Option<u64>,
    pub since: Option<String>,
}

targeted!(ReadArgs, DiffArgs, ChecksArgs, CommentsArgs);

/// Target and budget properties, plus `extra`.
fn schema(extra: Value) -> Value {
    let mut properties = target_properties("read");
    properties["max_output_bytes"] = json!({
        "type": "integer",
        "minimum": MIN_OUTPUT_BYTES,
        "maximum": MAX_OUTPUT_BYTES,
        "description": format!(
            "Largest result to return, in bytes of JSON (default {DEFAULT_OUTPUT_BYTES}). A \
             result cut to fit has complete: false"
        )
    });
    if let (Some(properties), Value::Object(extra)) = (properties.as_object_mut(), extra) {
        properties.extend(extra);
    }
    json!({"type": "object", "properties": properties, "additionalProperties": false})
}

pub(super) fn read(name: &str, description: &str, extra: Value) -> ToolSpec {
    spec(
        name,
        description,
        schema(extra),
        (true, true),
        ToolProgressKind::Read,
    )
}

pub(super) fn specs() -> Vec<ToolSpec> {
    vec![
        read(
            GET,
            "Read a GitHub pull request: title, body, state, draft, author, base and head \
             branches with their SHAs, mergeability, size and URL. Name it with pr_url, repo \
             and number, or repo and branch. A long body is cut to fit max_output_bytes \
             (body_truncated, complete: false).",
            json!({}),
        ),
        read(
            FILES,
            "List the files a pull request changes, with status, additions, deletions and any \
             previous name, without patches. Large lists are cut to fit max_output_bytes \
             (omitted_items, complete: false); GitHub lists at most 3000 files.",
            json!({}),
        ),
        read(
            DIFF,
            "Read a pull request's unified diff. With paths, only those files (matched by \
             current or previous name). A diff too large for GitHub's diff endpoint is \
             assembled from per-file patches (source: files_api), and files GitHub sends no \
             patch for are listed in files_without_patch. Cut to fit max_output_bytes \
             (truncated, complete: false).",
            json!({"paths": {
                "type": "array", "items": {"type": "string", "minLength": 1},
                "minItems": 1, "maxItems": MAX_DIFF_PATHS,
                "description": "Only these files, by repository path"
            }}),
        ),
        read(
            CHECKS,
            "Read the CI state of a pull request's head commit (or ref): the combined commit \
             status with each status context, and every check run with its conclusion, \
             details URL and output summary, plus counts by conclusion.",
            json!({"ref": {
                "type": "string", "minLength": 1, "maxLength": 255,
                "description": "Commit SHA, branch or tag to read instead of the head commit"
            }}),
        ),
        read(
            COMMENTS,
            "List a pull request's conversation comments, reviews and inline review comments \
             in one list, oldest first, each with kind, author, time, URL and body (inline \
             comments add path and line). With since, only items created at or after it. A \
             cut list has complete: false and next_since to continue from; when one second \
             holds more items than fit, next_since moves past it and same_second_skipped \
             counts the items left unread.",
            json!({"since": {
                "type": "string", "format": "date-time",
                "description": "ISO 8601 time, for example 2024-05-01T12:00:00Z"
            }}),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_args_take_their_extras() {
        let args: ChecksArgs =
            serde_json::from_value(json!({"pr_url": "u", "ref": "main", "max_output_bytes": 5000}))
                .unwrap();
        assert_eq!(args.git_ref.as_deref(), Some("main"));
        assert_eq!(args.target().pr_url, Some("u"));
        assert!(serde_json::from_value::<ReadArgs>(json!({"paths": []})).is_err());
        let args: DiffArgs = serde_json::from_value(json!({"paths": ["a"]})).unwrap();
        assert_eq!(args.paths.unwrap(), ["a"]);
    }
}
