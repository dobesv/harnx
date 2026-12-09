//! Fitting a content attribute under the byte cap without breaking its shape.

use serde_json::Value;

use super::leaves::{self, cut, cut_savings, serialized_str_len, visit_value, FLOOR};
use super::{attr, omit, omitted_placeholder, serialized_len};

/// A cut payload string keeps at least this many bytes before its
/// `…[truncated N bytes]` marker. Shorter strings are never cut.
pub const TRUNCATION_FLOOR_BYTES: usize = FLOOR;

/// How [`shrink`] may drop content once cutting payload strings down to
/// [`TRUNCATION_FLOOR_BYTES`] isn't enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShrinkPolicy {
    /// `gen_ai.input.messages`: drop whole messages from the oldest end. An
    /// assistant message with `tool_call` parts and the `tool` messages
    /// right after it go together. `omitted` counts messages.
    InputMessages,
    /// `gen_ai.output.messages`: drop parts from the end, last message
    /// first. `omitted` counts parts.
    OutputMessages,
    /// `gen_ai.system_instructions`: drop trailing parts. `omitted` counts
    /// parts.
    SystemInstructions,
    /// `gen_ai.tool.definitions`: drop trailing definitions. `omitted` counts
    /// definitions.
    ToolDefinitions,
    /// `gen_ai.tool.call.arguments` / `.result`, any JSON value: replace the
    /// whole value with the string `"[omitted N bytes]"`. `omitted` stays 0.
    ToolValue,
}

impl ShrinkPolicy {
    /// The policy for a GenAI content attribute name (see [`attr`]).
    pub fn for_attribute(name: &str) -> Option<Self> {
        Some(match name {
            attr::INPUT_MESSAGES => Self::InputMessages,
            attr::OUTPUT_MESSAGES => Self::OutputMessages,
            attr::SYSTEM_INSTRUCTIONS => Self::SystemInstructions,
            attr::TOOL_DEFINITIONS => Self::ToolDefinitions,
            attr::TOOL_CALL_ARGUMENTS | attr::TOOL_CALL_RESULT => Self::ToolValue,
            _ => return None,
        })
    }
}

/// The result of [`shrink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shrunk {
    /// Compact JSON, at most the requested `max_bytes` long.
    pub json: String,
    /// Whether anything was cut, dropped or replaced.
    pub truncated: bool,
    /// Array elements dropped (messages, parts or definitions, by policy).
    pub omitted: u64,
}

impl Shrunk {
    pub(super) fn new(json: String, truncated: bool, omitted: u64) -> Self {
        Self {
            json,
            truncated,
            omitted,
        }
    }
}

/// Serialize `value` as compact JSON of at most `max_bytes` bytes, keeping
/// the shape its attribute's schema expects.
///
/// When the value is too large, payload strings are cut first, each to the
/// same per-string budget, chosen as large as fits and never below
/// [`TRUNCATION_FLOOR_BYTES`]. Each cut string ends with
/// `…[truncated N bytes]`, N being the bytes removed from it. When strings at
/// the floor still don't fit, `policy` drops whole elements, and the budget
/// for the remaining strings is chosen again. Identity fields (`role`,
/// `type`, `id`, `name`, `mime_type`, `modality`) are never changed.
///
/// `max_bytes` below a few dozen bytes can't always be honoured: an empty
/// array (`[]`) or the omitted placeholder is the smallest result.
// qual:allow(iosp) — tries cutting, then the policy's fallback.
pub fn shrink(mut value: Value, policy: ShrinkPolicy, max_bytes: usize) -> Shrunk {
    let len = serialized_len(&value);
    if let Some((json, truncated)) = fit_by_cutting(&mut value, policy, max_bytes, len) {
        return Shrunk::new(json, truncated, 0);
    }
    if policy == ShrinkPolicy::ToolValue {
        let placeholder = Value::String(omitted_placeholder(len)).to_string();
        return Shrunk::new(placeholder, true, 0);
    }
    omit::omit_and_fit(value, policy, max_bytes)
}

/// Cut payload strings to the largest common budget that brings the value
/// (`len` bytes serialized) within `budget`. Returns the JSON and whether
/// anything was cut, or `None` when even the floor isn't enough.
// qual:allow(iosp) — binary search over the common cap, measuring each candidate.
pub(super) fn fit_by_cutting(
    value: &mut Value,
    policy: ShrinkPolicy,
    budget: usize,
    len: usize,
) -> Option<(String, bool)> {
    if len <= budget {
        return Some((value.to_string(), false));
    }
    let mut sizes = Vec::new();
    let mut longest = 0;
    visit_value(value, policy, &mut |text| {
        sizes.push(serialized_str_len(text));
        longest = longest.max(text.len());
    });
    let fits = |value: &mut Value, cap: usize| len - savings(value, policy, cap, &sizes) <= budget;
    if longest <= FLOOR || !fits(value, FLOOR) {
        return None;
    }
    // Nothing is cut at `longest`, so it doesn't fit; FLOOR does.
    let (mut low, mut high) = (FLOOR, longest);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if fits(value, mid) {
            low = mid;
        } else {
            high = mid;
        }
    }
    visit_value(value, policy, &mut |text| cut(text, low));
    let json = value.to_string();
    (json.len() <= budget).then_some((json, true))
}

fn savings(value: &mut Value, policy: ShrinkPolicy, cap: usize, sizes: &[usize]) -> usize {
    let mut index = 0;
    let mut saved = 0;
    leaves::visit_value(value, policy, &mut |text| {
        saved += cut_savings(text, cap, sizes[index]);
        index += 1;
    });
    saved
}
