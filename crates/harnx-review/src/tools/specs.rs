// SPDX-License-Identifier: MIT OR Apache-2.0

//! Arguments and advertised specs for the `reviews` tools.

use harnx_toolset::{CancellationGuarantee, ToolProgressKind, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};

/// Longest plan URL the schemas advertise; real ones are far shorter.
const PLAN_URL_MAX: usize = 1024;

/// Each call may compare a pushed head against GitHub before it answers.
pub(super) const TOOL_TIMEOUT_SECS: u64 = 60;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkArgs {
    pub repo: String,
    pub head: String,
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkPlanArgs {
    pub plan_url: String,
}

/// Identifies one submitted comment thread and the versions the caller last read. The review is
/// either a pushed head (`repo_id` and `head_sha`) or a plan (`plan_url`); [`Self::review`]
/// checks that exactly one was given.
#[derive(Deserialize)]
pub(super) struct ThreadArgs {
    #[serde(default)]
    pub repo_id: Option<u64>,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub plan_url: Option<String>,
    pub comment_id: String,
    pub generation: String,
    pub version: u64,
}

/// The review a thread belongs to.
pub(super) enum ThreadReview<'a> {
    Commit { repo_id: u64, head_sha: &'a str },
    Plan { plan_url: &'a str },
}

impl ThreadArgs {
    pub fn review(&self) -> Result<ThreadReview<'_>, &'static str> {
        review_target(
            self.repo_id,
            self.head_sha.as_deref(),
            self.plan_url.as_deref(),
        )
    }
}

fn review_target<'a>(
    repo_id: Option<u64>,
    head_sha: Option<&'a str>,
    plan_url: Option<&'a str>,
) -> Result<ThreadReview<'a>, &'static str> {
    match (repo_id, head_sha, plan_url) {
        (Some(repo_id), Some(head_sha), None) => Ok(ThreadReview::Commit { repo_id, head_sha }),
        (None, None, Some(plan_url)) => Ok(ThreadReview::Plan { plan_url }),
        _ => Err("name exactly one review: repo_id with head_sha (a pushed-head review), or plan_url (a plan review)"),
    }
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FeedbackArgs {
    pub repo_id: Option<u64>,
    pub head_sha: Option<String>,
    pub plan_url: Option<String>,
    pub generation: String,
    pub revision: Option<u64>,
    pub comment_id: Option<String>,
    pub byte_offset: Option<usize>,
}

impl FeedbackArgs {
    pub fn review(&self) -> Result<ThreadReview<'_>, &'static str> {
        review_target(
            self.repo_id,
            self.head_sha.as_deref(),
            self.plan_url.as_deref(),
        )
    }
}

fn completed_default() -> bool {
    true
}

pub(super) fn all() -> Vec<ToolSpec> {
    vec![
        spec(
            "link",
            "Create a shared review link for a pushed branch or commit and register this session. \
             When the user submits the review, its comments arrive in this session as a new message. \
             Returns the URL to give the user plus the repo, head_sha and generation that reply and resolve take.",
            json!({
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "pattern": "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", "description": "GitHub owner/name"},
                    "head": {"type": "string", "minLength": 1, "maxLength": 255, "description": "Pushed branch name to review. Pass the branch name, not its commit id: it lets the review page offer GitHub's pull request link. A full 40-character commit id is also accepted"},
                    "base": {"type": "string", "minLength": 1, "maxLength": 255, "description": "Omit to use the repository's default branch. Otherwise pass the name of the branch the pull request targets"}
                },
                "required": ["repo", "head"],
                "additionalProperties": false
            }),
            true,
        ),
        spec(
            "link_plan",
            "Create a review link for a harnx plan (its index, tasks, notes and linked attachments) and register this session. \
             When the user submits the review, its comments arrive in this session as a new message. \
             Returns the URL to give the user plus the plan_url and generation that reply and resolve take. \
             The URL carries the review's access token: give it only to the people who should review the plan.",
            json!({
                "type": "object",
                "properties": {
                    "plan_url": {"type": "string", "pattern": "^cid:plan:", "maxLength": PLAN_URL_MAX, "description": "Plan index URL (cid:plan:<agent>/<session>/<slug>), not a task or note URL"}
                },
                "required": ["plan_url"],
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
        ToolSpec {
            read_only_hint: true,
            ..spec(
                "feedback",
                "Read submitted feedback for a linked pushed-head or plan review. Small results contain comments and reviewers; large results contain bounded submitted_review_json text pages. Concatenate text and parse JSON after next_byte_offset is null. Continue with the same target, generation, revision, comment_id and returned next_byte_offset as byte_offset. On feedback_changed discard pages and restart without revision or byte_offset. Drafts stay private.",
                feedback_schema(),
                true,
            )
        },
    ]
}

fn feedback_schema() -> Value {
    let mut properties = review_properties();
    properties["revision"] = json!({"type": "integer", "minimum": 1, "description": "Pin the returned review revision; required on continuation"});
    properties["byte_offset"] = json!({"type": "integer", "minimum": 0, "description": "Use 0 to request pages explicitly, then each returned next_byte_offset"});
    json!({"type": "object", "properties": properties, "required": ["generation"], "additionalProperties": false})
}

fn thread_schema(field: &str, schema: Value, required: bool) -> Value {
    let mut required_fields = vec!["comment_id", "generation", "version"];
    if required {
        required_fields.push(field);
    }
    let mut properties = review_properties();
    properties["version"] = json!({"type": "integer", "minimum": 1});
    properties[field] = schema;
    json!({
        "type": "object",
        "properties": properties,
        "required": required_fields,
        "additionalProperties": false
    })
}

fn review_properties() -> Value {
    json!({
        "repo_id": {"type": "integer", "minimum": 1, "description": "Pushed-head review: the repo id reviews_link returned; pass with head_sha, without plan_url"},
        "head_sha": {"type": "string", "pattern": "^[0-9a-fA-F]{40}$", "description": "Pushed-head review: the head_sha reviews_link returned; pass with repo_id"},
        "plan_url": {"type": "string", "pattern": "^cid:plan:", "maxLength": PLAN_URL_MAX, "description": "Plan review: the plan_url reviews_link_plan returned; pass instead of repo_id and head_sha"},
        "comment_id": {"type": "string", "minLength": 1, "maxLength": 128},
        "generation": {"type": "string", "minLength": 1, "maxLength": 128}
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

    #[test]
    fn a_thread_names_exactly_one_review() {
        let thread = |extra: Value| {
            let mut args = json!({"comment_id": "c", "generation": "g", "version": 1});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value::<ThreadArgs>(args).unwrap()
        };
        let sha = "a".repeat(40);
        assert!(matches!(
            thread(json!({"repo_id": 1, "head_sha": sha})).review(),
            Ok(ThreadReview::Commit { repo_id: 1, .. })
        ));
        assert!(matches!(
            thread(json!({"plan_url": "cid:plan:a/b/c"})).review(),
            Ok(ThreadReview::Plan {
                plan_url: "cid:plan:a/b/c"
            })
        ));
        for wrong in [
            json!({}),
            json!({"repo_id": 1}),
            json!({"head_sha": sha}),
            json!({"head_sha": sha, "plan_url": "cid:plan:a/b/c"}),
            json!({"repo_id": 1, "head_sha": sha, "plan_url": "cid:plan:a/b/c"}),
        ] {
            assert!(thread(wrong.clone()).review().is_err(), "{wrong}");
        }
    }

    #[test]
    fn every_schema_closes_its_properties() {
        for spec in all() {
            assert_eq!(
                spec.input_schema["additionalProperties"], false,
                "{}",
                spec.name
            );
        }
    }
}
