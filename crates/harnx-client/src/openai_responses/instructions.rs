//! Keep compatibility decisions at the client boundary: a model name alone
//! cannot establish what a third-party Responses implementation accepts.

use super::{json, Model, ResponsesInstructions, Value};

// OpenAI's prompt-caching guide dates append-after-input instructions to GPT-6.2.
// See docs/providers.md for the source, compatibility policy, and measured usage.
const FIRST_APPEND_VERSION: (u32, u32) = (6, 2);

#[cfg(test)]
pub(crate) mod tests;

pub(crate) fn resolve(
    configured: Option<ResponsesInstructions>,
    model: &Model,
    first_party: bool,
) -> ResponsesInstructions {
    configured.unwrap_or_else(|| {
        if first_party && appends_instructions(model.real_name()) {
            ResponsesInstructions::Developer
        } else {
            ResponsesInstructions::TopLevel
        }
    })
}

fn appends_instructions(model: &str) -> bool {
    let Some(version) = model.strip_prefix("gpt-").and_then(|s| s.split('-').next()) else {
        return false;
    };
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    match (major.parse::<u32>(), minor.parse::<u32>()) {
        (Ok(major), Ok(minor)) => (major, minor) >= FIRST_APPEND_VERSION,
        _ => false,
    }
}

pub(super) fn apply(
    input: &mut Vec<Value>,
    instructions: Option<String>,
    placement: ResponsesInstructions,
) -> Option<String> {
    let instructions = instructions?;
    if placement == ResponsesInstructions::Developer {
        // All content is kept at developer priority, once, before any history.
        input.insert(
            0,
            json!({
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": instructions}],
            }),
        );
        None
    } else {
        Some(instructions)
    }
}
