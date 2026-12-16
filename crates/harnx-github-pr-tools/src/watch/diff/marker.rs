// SPDX-License-Identifier: MIT OR Apache-2.0

//! The attribution marker harnx's GitHub tools append to comments they post:
//! `<!-- coding-agent:v1 {"session_id":"…",…} -->` at the end of the body.

use serde_json::Value;

const MARKER_PREFIX: &str = "<!-- coding-agent:v1 ";
const MARKER_SUFFIX: &str = " -->";

/// Whether `body` carries an attribution marker at all.
pub(crate) fn has_marker(body: &str) -> bool {
    body.contains(MARKER_PREFIX)
}

/// The `session_id` of the last attribution marker in `body`, if any.
pub(super) fn session_id(body: &str) -> Option<String> {
    let (_, rest) = body.rsplit_once(MARKER_PREFIX)?;
    let (json, _) = rest.split_once(MARKER_SUFFIX)?;
    serde_json::from_str::<Value>(json)
        .ok()?
        .get("session_id")?
        .as_str()
        .map(str::to_owned)
}
