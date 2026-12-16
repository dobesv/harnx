// SPDX-License-Identifier: MIT OR Apache-2.0

//! Arguments and specs for the tools that change a pull request: its title and
//! description, a top-level comment and a published artifact document.

use super::{spec, target_properties, targeted, Targeted};
use crate::pr_ref::PrArgs;
use harnx_toolset::{ToolProgressKind, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};

pub const UPDATE: &str = "update_pull_request";
pub const COMMENT: &str = "comment_on_pull_request";
pub const PUBLISH_ARTIFACT: &str = "publish_pull_request_artifact";

/// The longest artifact name GitHub accepts, in characters.
pub(crate) const MAX_ARTIFACT_NAME_CHARS: usize = 231;
/// The largest artifact body accepted, measured as its JSON-encoded string.
pub(crate) const MAX_ARTIFACT_BODY_ENCODED_BYTES: usize = 262_144;
/// GitHub's limit on comment and pull request bodies, in characters.
pub(crate) const MAX_GITHUB_BODY_CHARS: usize = 65_536;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct UpdateArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct CommentArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub body: String,
}

/// An artifact's document type.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(in crate::tools) enum ArtifactType {
    /// Markdown.
    #[default]
    Generic,
    /// HTML source.
    EmbeddedHtml,
}

impl ArtifactType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::EmbeddedHtml => "embedded_html",
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct PublishArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub name: String,
    pub body: String,
    #[serde(rename = "type", default)]
    pub kind: ArtifactType,
    pub commit_oid: Option<String>,
}

targeted!(UpdateArgs, CommentArgs, PublishArgs);

fn object(mut properties: Value, extra: Value, required: &[&str]) -> Value {
    if let (Some(properties), Value::Object(extra)) = (properties.as_object_mut(), extra) {
        properties.extend(extra);
    }
    let mut schema =
        json!({"type": "object", "properties": properties, "additionalProperties": false});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

fn update_spec() -> ToolSpec {
    let update = object(
        target_properties("updated"),
        json!({
            "title": {"type": "string", "minLength": 1, "description": "New title"},
            "body": {
                "type": "string", "maxLength": MAX_GITHUB_BODY_CHARS,
                "description": "New description (Markdown); replaces the whole description, empty clears it"
            }
        }),
        &[],
    );
    spec(
        UPDATE,
        "Change a pull request's title and/or description. Pass at least one; only the \
         fields given change. Returns the number, title, URL and update time.",
        update,
        (false, false),
        ToolProgressKind::Edit,
    )
}

fn comment_spec() -> ToolSpec {
    let comment = object(
        target_properties("commented on"),
        json!({"body": {
            "type": "string", "minLength": 1, "maxLength": MAX_GITHUB_BODY_CHARS,
            "description": "Comment text (Markdown)"
        }}),
        &["body"],
    );
    spec(
        COMMENT,
        "Post a top-level comment on a pull request. Not retried: on an unclear failure \
         check list_pull_request_comments before posting again. Returns the comment's id \
         and html_url.",
        comment,
        (false, false),
        ToolProgressKind::Edit,
    )
}

fn publish_spec() -> ToolSpec {
    let publish = object(
        target_properties("given the artifact"),
        json!({
            "name": {
                "type": "string", "minLength": 1, "maxLength": MAX_ARTIFACT_NAME_CHARS,
                "description": "Artifact name: letters, digits, combining marks, spaces, '.', '-' and '_'; \
                    starts with a letter or digit, ends with a letter, digit or combining mark, \
                    not all digits. Publishing again under the same name adds a version."
            },
            "body": {
                "type": "string", "minLength": 1,
                "description": "The document: Markdown for generic, HTML source for embedded_html. \
                    At most 262144 bytes once JSON-encoded (quotes, backslashes and control \
                    characters count double or more)."
            },
            "type": {
                "type": "string", "enum": ["generic", "embedded_html"],
                "description": "generic (Markdown, default) or embedded_html; an existing artifact keeps its type"
            },
            "commit_oid": {
                "type": "string", "pattern": "^([0-9a-f]{40}|[0-9a-f]{64})$",
                "description": "Full commit SHA this version describes, usually the head commit reviewed"
            }
        }),
        &["name", "body"],
    );
    spec(
        PUBLISH_ARTIFACT,
        "Create or update a named artifact document (Markdown or HTML) on a pull request. \
         Publishing again under the same name adds a new version of your artifact and \
         keeps the old ones. GitHub's artifacts API is a public preview. Returns the \
         artifact number, whether it was created, and its html_url when known.",
        publish,
        (false, false),
        ToolProgressKind::Edit,
    )
}

pub(super) fn specs() -> Vec<ToolSpec> {
    vec![update_spec(), comment_spec(), publish_spec()]
}
