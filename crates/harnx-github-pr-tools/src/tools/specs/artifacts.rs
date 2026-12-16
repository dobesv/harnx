// SPDX-License-Identifier: MIT OR Apache-2.0

//! Arguments and specs for the pull request artifact tools.

use super::{read::read, spec, target_properties, targeted, Targeted};
use crate::pr_ref::PrArgs;
use harnx_toolset::{ToolProgressKind, ToolSpec};
use serde::Deserialize;
use serde_json::json;

pub const LIST_ARTIFACTS: &str = "list_pull_request_artifacts";
pub const GET_ARTIFACT: &str = "get_pull_request_artifact";
pub const READ_ATTACHMENT: &str = "read_pull_request_artifact_attachment";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct ArtifactListArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub max_output_bytes: Option<u64>,
    pub commit_oid: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct ArtifactGetArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub max_output_bytes: Option<u64>,
    pub artifact_number: u64,
    pub body_offset: Option<u64>,
    pub expected_body_sha256: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::tools) struct AttachmentArgs {
    pub pr_url: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub branch: Option<String>,
    pub artifact_number: u64,
    pub url: String,
}

targeted!(ArtifactListArgs, ArtifactGetArgs, AttachmentArgs);

fn artifact_number() -> serde_json::Value {
    json!({"type": "integer", "minimum": 1, "description": "The artifact's number on the pull request"})
}

pub(super) fn specs() -> Vec<ToolSpec> {
    let mut attachment = target_properties("read");
    attachment["artifact_number"] = artifact_number();
    attachment["url"] = json!({
        "type": "string", "format": "uri",
        "description": "One of the artifact's attachment_urls"
    });
    let mut get = read(
        GET_ARTIFACT,
        "Read one pull request artifact by number: its body (Markdown, or HTML source \
         for embedded_html) and attachment URLs. A body over max_output_bytes comes in \
         pages: call again with body_offset set to next_body_offset and \
         expected_body_sha256 set to body_sha256; artifact_changed means the body \
         changed, so start again from 0.",
        json!({
            "artifact_number": artifact_number(),
            "body_offset": {
                "type": "integer", "minimum": 0,
                "description": "UTF-8 byte offset to read the body from (default 0)"
            },
            "expected_body_sha256": {
                "type": "string", "pattern": "^[0-9a-f]{64}$",
                "description": "body_sha256 from the first page; required with body_offset over 0"
            }
        }),
    );
    get.input_schema["required"] = json!(["artifact_number"]);
    vec![
        read(
            LIST_ARTIFACTS,
            "List the artifacts (reports, test results, HTML pages) attached to a pull \
             request, without their bodies: number, name, type, commit, creator, times, \
             body size and attachment URLs. By default each artifact's newest version for \
             the head commit; commit_oid picks another commit or all. GitHub's artifacts \
             API is a public preview.",
            json!({"commit_oid": {
                "type": "string",
                "pattern": "^(current|all|[0-9a-f]{40}|[0-9a-f]{64})$",
                "description": "current (the head commit, default), all, or a full commit SHA"
            }}),
        ),
        get,
        spec(
            READ_ATTACHMENT,
            "Download a file attached to a pull request artifact (one of its \
             attachment_urls) into this session's attachments, at most 5 MiB. PNG, JPEG, \
             GIF and WebP images are shown to you; MP4, QuickTime, WebM and SVG files \
             return a cid_url to pass on without being shown.",
            json!({
                "type": "object",
                "properties": attachment,
                "required": ["artifact_number", "url"],
                "additionalProperties": false
            }),
            (true, true),
            ToolProgressKind::Read,
        ),
    ]
}
