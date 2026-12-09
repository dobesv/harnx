//! What of a script tool's stdout the model may see in a failure payload.

use std::borrow::Cow;

use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};
use harnx_core::script_tool::ScriptToolOutput;
use harnx_core::tool_audience::{has_user_only_blocks, without_user_only_blocks};
use serde_json::Value;

use super::outcome::ScriptToolOutcome;

/// Stands in for `output: mcp` stdout in a failure payload when it doesn't
/// parse and would have to be cut: user-only blocks can't be found in it.
pub(super) const STDOUT_UNFILTERED: &str =
    "[stdout omitted: it is not a complete JSON value, so content addressed only to the user can't be removed from it]";

impl ScriptToolOutcome {
    /// Stdout as the model may see it. `output: mcp` stdout that parses is
    /// projected like a successful result: no `structuredContent` for a
    /// direct call and no user-only content blocks. `None` when it doesn't
    /// parse (or the capture cap cut it), since nothing can be filtered.
    pub(super) fn visible_stdout(&self) -> Option<Cow<'_, str>> {
        let stdout = &self.result.stdout;
        if self.output != ScriptToolOutput::Mcp {
            return Some(Cow::Borrowed(stdout));
        }
        if self.result.stdout_truncated {
            return None;
        }
        let mut value = serde_json::from_str::<Value>(stdout.trim()).ok()?;
        let structured = match self.structured_result {
            true => None,
            false => value
                .as_object_mut()
                .and_then(|fields| fields.remove("structuredContent")),
        };
        if structured.is_none() && !has_user_only_blocks(&value) {
            return Some(Cow::Borrowed(stdout));
        }
        Some(Cow::Owned(without_user_only_blocks(&value).to_string()))
    }

    /// Stdout that can't be filtered: whole when nothing would cut it,
    /// otherwise [`STDOUT_UNFILTERED`].
    pub(super) fn unfiltered_stdout(&self, opts: &TruncateOpts) -> String {
        let sanitized = sanitize_output_text(&self.result.stdout);
        match !self.result.stdout_truncated && truncate_output(&sanitized, opts) == sanitized {
            true => sanitized,
            false => STDOUT_UNFILTERED.to_owned(),
        }
    }
}
