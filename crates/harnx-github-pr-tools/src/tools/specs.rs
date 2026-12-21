// SPDX-License-Identifier: MIT OR Apache-2.0

//! Arguments and advertised specs for the `github_pr` tools.

mod artifacts;
mod read;
mod write;

pub(super) use artifacts::{ArtifactGetArgs, ArtifactListArgs, AttachmentArgs};
pub use artifacts::{GET_ARTIFACT, LIST_ARTIFACTS, READ_ATTACHMENT};
pub(crate) use read::MAX_DIFF_PATHS;
pub(super) use read::{ChecksArgs, CommentsArgs, DiffArgs, ReadArgs};
pub use read::{CHECKS, COMMENTS, DIFF, FILES, GET};
pub(super) use write::{CommentArgs, PublishArgs, UpdateArgs};
pub use write::{COMMENT, PUBLISH_ARTIFACT, UPDATE};
pub(crate) use write::{
    MAX_ARTIFACT_BODY_ENCODED_BYTES, MAX_ARTIFACT_NAME_CHARS, MAX_GITHUB_BODY_CHARS,
};

use crate::pr_ref::PrArgs;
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
    pub head_owner: Option<String>,
    pub base: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UnwatchArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub head_owner: Option<String>,
    pub base: Option<String>,
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListArgs {}

/// Arguments that name one pull request (`pr_url`, `repo` and `number`, or `repo` and `branch`).
pub(super) trait Targeted {
    fn target(&self) -> PrArgs<'_>;
}

macro_rules! targeted {
    ($($args:ty),+) => {$(
        impl Targeted for $args {
            fn target(&self) -> PrArgs<'_> {
                PrArgs {
                    pr_url: self.pr_url.as_deref(),
                    repo: self.repo.as_deref(),
                    number: self.number,
                    branch: self.branch.as_deref(),
                }
            }
        }
    )+};
}
pub(super) use targeted;

targeted!(WatchArgs);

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

/// The watch tools' targets: a branch may name its head owner and base, and a
/// branch watch doesn't need its pull request to exist yet.
fn watch_properties(branch: &str) -> Value {
    let mut properties = target_properties("");
    properties["branch"]["description"] = json!(branch);
    properties["head_owner"] = json!({
        "type": "string", "pattern": "^[A-Za-z0-9_.-]+$",
        "description": "Owner of the fork the branch lives in, with branch (default: the repo owner; branch may also be written FORK:BRANCH)"
    });
    properties["base"] = json!({
        "type": "string", "minLength": 1, "maxLength": 255,
        "description": "Only a pull request into this base branch, with branch"
    });
    properties
}

pub fn all() -> Vec<ToolSpec> {
    let mut unwatch = watch_properties(
        "Head branch in repo: removes this session's watches of it (every base unless base is given), or the watch of its single open pull request",
    );
    unwatch["all"] = json!({"type": "boolean", "description": "Stop every watch of this session"});
    let mut specs = vec![
        spec(
            WATCH,
            "Watch a GitHub pull request for this session. New comments, reviews, failed checks, \
             merge conflicts and the merge or close arrive in this session as a new message, \
             polled every few minutes; the watch stops by itself once the pull request is \
             merged or closed. Name the PR with pr_url, with repo and number, or with repo and \
             branch. A branch with no open pull request yet is watched until one is opened \
             (status waiting_for_pr), then its pull request is watched. Calling again renews \
             the watch for another three days. Returns the failures and conflicts that \
             already exist.",
            json!({"type": "object", "properties": watch_properties(
                "Head branch in repo; its open pull request is watched, or the first one opened from it"
            ), "additionalProperties": false}),
            (true, false),
            ToolProgressKind::Other,
        ),
        spec(
            UNWATCH,
            "Stop watching a pull request (pr_url, repo and number, or repo and branch with the \
             same head_owner and base it was watched with) or, with all=true, every pull \
             request this session watches.",
            json!({"type": "object", "properties": unwatch, "additionalProperties": false}),
            (true, false),
            ToolProgressKind::Delete,
        ),
        spec(
            LIST,
            "List the pull requests and branches this session watches, with each one's status \
             (watching, or waiting_for_pr for a branch with no pull request yet), when it \
             expires and its last error.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            (true, true),
            ToolProgressKind::Read,
        ),
    ];
    specs.extend(read::specs());
    specs.extend(artifacts::specs());
    specs.extend(write::specs());
    specs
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
    fn tools_with_kinds_and_timeouts() {
        let specs = all();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                WATCH,
                UNWATCH,
                LIST,
                GET,
                FILES,
                DIFF,
                CHECKS,
                COMMENTS,
                LIST_ARTIFACTS,
                GET_ARTIFACT,
                READ_ATTACHMENT,
                UPDATE,
                COMMENT,
                PUBLISH_ARTIFACT
            ]
        );
        let kinds: Vec<_> = specs.iter().map(ToolSpec::kind).collect();
        let mut expected = vec![
            Some(ToolProgressKind::Other),
            Some(ToolProgressKind::Delete),
        ];
        expected.extend([Some(ToolProgressKind::Read); 9]);
        expected.extend([Some(ToolProgressKind::Edit); 3]);
        assert_eq!(kinds, expected);
        assert!(specs.iter().all(|s| s.timeout_secs == Some(60)));
        assert!(!specs[0].read_only_hint && !specs[1].read_only_hint);
        assert!(specs[2..11]
            .iter()
            .all(|s| s.read_only_hint && s.idempotent_hint));
        assert!(specs[11..]
            .iter()
            .all(|s| !s.read_only_hint && !s.idempotent_hint));
        assert_eq!(specs[12].input_schema["required"], json!(["body"]));
        assert_eq!(specs[13].input_schema["required"], json!(["name", "body"]));
        assert!(specs[11..]
            .iter()
            .all(|s| s.input_schema["additionalProperties"] == false));
        for read in &specs[3..10] {
            let properties = &read.input_schema["properties"];
            assert_eq!(
                properties["max_output_bytes"]["minimum"], 4096,
                "{}",
                read.name
            );
            assert_eq!(
                properties["max_output_bytes"]["maximum"], 524_288,
                "{}",
                read.name
            );
            assert!(properties["pr_url"].is_object(), "{}", read.name);
            assert_eq!(read.input_schema["additionalProperties"], false);
        }
        let attachment = &specs[10].input_schema;
        assert_eq!(attachment["required"], json!(["artifact_number", "url"]));
        assert_eq!(attachment["additionalProperties"], false);
        assert_eq!(
            specs[9].input_schema["required"],
            json!(["artifact_number"])
        );
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        let error = serde_json::from_value::<WatchArgs>(json!({"url": "x"})).unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }

    /// Branch watches change only the three watch tools; every other tool's spec is
    /// pinned as it was before them.
    #[test]
    fn the_other_tools_keep_their_specs() {
        let others: Vec<ToolSpec> = all()
            .into_iter()
            .filter(|spec| ![WATCH, UNWATCH, LIST].contains(&spec.name.as_str()))
            .collect();
        let pinned: Value = serde_json::from_str(include_str!("specs/other_tools.json")).unwrap();
        assert_eq!(serde_json::to_value(others).unwrap(), pinned);
    }
}
