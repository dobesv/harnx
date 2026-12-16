// SPDX-License-Identifier: MIT OR Apache-2.0

//! Arguments and advertised specs for the `github_pr` tools.

use harnx_toolset::{CancellationGuarantee, ToolProgressKind, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};

pub const WATCH: &str = "watch_pull_request";
pub const UNWATCH: &str = "unwatch_pull_request";
pub const LIST: &str = "list_pull_request_watches";

/// Registration reads the pull request from GitHub before it answers.
const TOOL_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WatchArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UnwatchArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListArgs {}

/// `branch_effect` finishes the branch description: what happens to its open pull request.
fn target_properties(branch_effect: &str) -> Value {
    json!({
        "pr_url": {"type": "string", "description": "Pull request URL, https://github.com/OWNER/REPO/pull/NUMBER"},
        "repo": {"type": "string", "pattern": "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", "description": "OWNER/REPO, with number or branch"},
        "number": {"type": "integer", "minimum": 1, "description": "Pull request number in repo"},
        "branch": {
            "type": "string", "minLength": 1, "maxLength": 255,
            "description": format!("Head branch in repo; its single open pull request is {branch_effect}")
        }
    })
}

pub fn all() -> Vec<ToolSpec> {
    let mut unwatch = target_properties("unwatched");
    unwatch["all"] = json!({"type": "boolean", "description": "Stop every watch of this session"});
    vec![
        spec(
            WATCH,
            "Watch a GitHub pull request for this session. New comments, reviews, failed checks, \
             merge conflicts and the merge or close arrive in this session as a new message, \
             polled every few minutes. Name the PR with pr_url, with repo and number, or with \
             repo and branch. Calling again renews the watch for another three days. Returns \
             the failures and conflicts that already exist.",
            json!({"type": "object", "properties": target_properties("watched"), "additionalProperties": false}),
            (true, false),
            ToolProgressKind::Other,
        ),
        spec(
            UNWATCH,
            "Stop watching a pull request (pr_url, repo and number, or repo and branch for its \
             open pull request) or, with all=true, every pull request this session watches.",
            json!({"type": "object", "properties": unwatch, "additionalProperties": false}),
            (true, false),
            ToolProgressKind::Delete,
        ),
        spec(
            LIST,
            "List the pull requests this session watches, with when each expires and its last error.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            (true, true),
            ToolProgressKind::Read,
        ),
    ]
}

fn spec(
    name: &str,
    description: &str,
    input_schema: Value,
    (idempotent, read_only): (bool, bool),
    kind: ToolProgressKind,
) -> ToolSpec {
    ToolSpec {
        cancellation_guarantee: CancellationGuarantee::HardOnDrop,
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema,
        idempotent_hint: idempotent,
        read_only_hint: read_only,
        timeout_secs: Some(TOOL_TIMEOUT_SECS),
        meta: None,
    }
    .with_kind(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_tools_with_kinds_and_timeouts() {
        let specs = all();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, [WATCH, UNWATCH, LIST]);
        let kinds: Vec<_> = specs.iter().map(ToolSpec::kind).collect();
        assert_eq!(
            kinds,
            [
                Some(ToolProgressKind::Other),
                Some(ToolProgressKind::Delete),
                Some(ToolProgressKind::Read)
            ]
        );
        assert!(specs.iter().all(|s| s.timeout_secs == Some(60)));
        assert!(specs[2].read_only_hint && !specs[0].read_only_hint);
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        let error = serde_json::from_value::<WatchArgs>(json!({"url": "x"})).unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }
}
