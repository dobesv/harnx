//! Controls shared by the six read/list schemas, kept out of mutations.

use super::{blank_as_none, default_open_status};
use rmcp::schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListPlansParams {
    /// Positive compact serialized response-envelope budget in bytes (default 131072).
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub(crate) max_output_bytes: Option<usize>,
    /// Inapplicable to lists; non-null values are rejected. Use a getter.
    #[serde(default)]
    pub(crate) head_lines: Option<usize>,
    /// Inapplicable to lists; non-null values are rejected. Use a getter.
    #[serde(default)]
    pub(crate) tail_lines: Option<usize>,
    /// Lists fit a whole-record prefix with continuation in auto (default), head_tail and outline; error requires the ordinary page intact. No textual cuts or outlines.
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("enum" = ["auto", "head_tail", "outline", "error", null]))]
    pub(crate) on_overflow: Option<harnx_structure::overflow::OverflowMode>,
    /// Optional 64-character session owner key. Defaults to the caller's session
    /// when present; otherwise lists every session. Conflicts with all_sessions: true.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub(crate) owner: Option<String>,
    /// List every session instead of defaulting to the caller's session (default false).
    #[serde(default)]
    pub(crate) all_sessions: bool,
    /// Maximum plans per page. Defaults to 20; clamped to 1..100.
    #[serde(default)]
    pub(crate) limit: Option<u64>,
    /// Opaque next_cursor from the previous page with the same scope. Omit for
    /// the first page. Returns {items, next_cursor}; null next_cursor means done.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetPlanParams {
    /// Positive compact serialized response-envelope budget in bytes (default 131072).
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub(crate) max_output_bytes: Option<usize>,
    /// Select literal body lines only, preserving terminators. Zero selects none; head/tail overlap is returned once.
    #[serde(default)]
    pub(crate) head_lines: Option<usize>,
    /// Select literal body lines only, preserving terminators. Zero selects none; head/tail overlap is returned once.
    #[serde(default)]
    pub(crate) tail_lines: Option<usize>,
    /// auto (default) discovers an outline when useful; head_tail previews text; outline prefers an outline. Scripts and explicit line selection use head_tail; outline conflicts with line selection. error returns the entire selected document or fails, including scripts.
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("enum" = ["auto", "head_tail", "outline", "error", null]))]
    pub(crate) on_overflow: Option<harnx_structure::overflow::OverflowMode>,
    /// Full plan URL, for example `cid:plan:pantheon%2Fatlas/armDRA/my-plan`.
    pub(crate) plan: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListTasksParams {
    /// Positive compact serialized response-envelope budget in bytes (default 131072).
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub(crate) max_output_bytes: Option<usize>,
    /// Inapplicable to lists; non-null values are rejected. Use a getter.
    #[serde(default)]
    pub(crate) head_lines: Option<usize>,
    /// Inapplicable to lists; non-null values are rejected. Use a getter.
    #[serde(default)]
    pub(crate) tail_lines: Option<usize>,
    /// Lists fit a whole-record prefix with continuation in auto (default), head_tail and outline; error requires the ordinary page intact. No textual cuts or outlines.
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("enum" = ["auto", "head_tail", "outline", "error", null]))]
    pub(crate) on_overflow: Option<harnx_structure::overflow::OverflowMode>,
    /// Full plan URL. Only tasks in this plan are listed.
    pub(crate) plan: String,
    /// Status filter (default open; all disables it). Applied within each key
    /// page, so even an empty items array may have a next_cursor.
    #[serde(default = "default_open_status")]
    pub(crate) filter: String,
    /// Optional tag filter, applied within each key page.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub(crate) tag: Option<String>,
    /// Maximum task keys examined per page. Defaults to 20; clamped to 1..100.
    #[serde(default)]
    pub(crate) limit: Option<u64>,
    /// Opaque next_cursor from the previous page for this plan. Keep filters
    /// unchanged. Returns {items, next_cursor}; null next_cursor means done.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetTaskParams {
    /// Positive compact serialized response-envelope budget in bytes (default 16384).
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub(crate) max_output_bytes: Option<usize>,
    /// Select literal body lines only, preserving terminators. Zero selects none; head/tail overlap is returned once.
    #[serde(default)]
    pub(crate) head_lines: Option<usize>,
    /// Select literal body lines only, preserving terminators. Zero selects none; head/tail overlap is returned once.
    #[serde(default)]
    pub(crate) tail_lines: Option<usize>,
    /// auto (default) discovers an outline when useful; head_tail previews text; outline prefers an outline. Scripts and explicit line selection use head_tail; outline conflicts with line selection. error returns the entire selected document or fails, including scripts.
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("enum" = ["auto", "head_tail", "outline", "error", null]))]
    pub(crate) on_overflow: Option<harnx_structure::overflow::OverflowMode>,
    pub(crate) plan: String,
    /// Full task URL belonging to `plan`.
    pub(crate) id: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListNotesParams {
    /// Positive compact serialized response-envelope budget in bytes (default 131072).
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub(crate) max_output_bytes: Option<usize>,
    /// Inapplicable to lists; non-null values are rejected. Use a getter.
    #[serde(default)]
    pub(crate) head_lines: Option<usize>,
    /// Inapplicable to lists; non-null values are rejected. Use a getter.
    #[serde(default)]
    pub(crate) tail_lines: Option<usize>,
    /// Lists fit a whole-record prefix with continuation in auto (default), head_tail and outline; error requires the ordinary page intact. No textual cuts or outlines.
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("enum" = ["auto", "head_tail", "outline", "error", null]))]
    pub(crate) on_overflow: Option<harnx_structure::overflow::OverflowMode>,
    /// Full plan URL. Only notes in this plan are listed.
    pub(crate) plan: String,
    /// Maximum notes per page. Defaults to 20; clamped to 1..100.
    #[serde(default)]
    pub(crate) limit: Option<u64>,
    /// Opaque next_cursor from the previous page for this plan. Omit for the
    /// first page. Returns {items, next_cursor}; null next_cursor means done.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetNoteParams {
    /// Positive compact serialized response-envelope budget in bytes (default 16384).
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub(crate) max_output_bytes: Option<usize>,
    /// Select literal body lines only, preserving terminators. Zero selects none; head/tail overlap is returned once.
    #[serde(default)]
    pub(crate) head_lines: Option<usize>,
    /// Select literal body lines only, preserving terminators. Zero selects none; head/tail overlap is returned once.
    #[serde(default)]
    pub(crate) tail_lines: Option<usize>,
    /// auto (default) discovers an outline when useful; head_tail previews text; outline prefers an outline. Scripts and explicit line selection use head_tail; outline conflicts with line selection. error returns the entire selected document or fails, including scripts.
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("enum" = ["auto", "head_tail", "outline", "error", null]))]
    pub(crate) on_overflow: Option<harnx_structure::overflow::OverflowMode>,
    pub(crate) plan: String,
    /// Bare note ID or full note URL belonging to `plan`.
    pub(crate) note_id: String,
}

macro_rules! read_options {
    ($($params:ty),+) => {$(
        impl $params {
            pub(crate) fn read_options(&self) -> crate::server::bounded::ReadOptions {
                crate::server::bounded::ReadOptions {
                    max_output_bytes: self.max_output_bytes,
                    head_lines: self.head_lines,
                    tail_lines: self.tail_lines,
                    on_overflow: self.on_overflow,
                }
            }
        }
    )+};
}

read_options!(
    GetPlanParams,
    GetTaskParams,
    GetNoteParams,
    ListPlansParams,
    ListTasksParams,
    ListNotesParams
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_schema_is_nullable_and_lists_all_native_modes() {
        let schema = GetNoteParams::json_schema(&mut rmcp::schemars::SchemaGenerator::default());
        let value = serde_json::to_value(schema).unwrap();
        assert_eq!(
            value["properties"]["on_overflow"]["type"],
            serde_json::json!(["string", "null"])
        );
        assert_eq!(
            value["properties"]["on_overflow"]["enum"],
            serde_json::json!(["auto", "head_tail", "outline", "error", null])
        );
    }
}
