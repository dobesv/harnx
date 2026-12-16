// SPDX-License-Identifier: MIT OR Apache-2.0

//! The output budget every read tool honors (`max_output_bytes`). The budget bounds the
//! compact JSON encoding of the tool result, so escapes and multibyte text count at their
//! encoded size. Text is cut on character boundaries; lists drop trailing items. Anything
//! cut sets `complete: false` with a flag saying what was cut; a result whose smallest form
//! (no list items, empty text) is still over the budget is `output_budget_too_small`.

use super::fail;
use harnx_toolset::ToolInvokeError;
use serde_json::Value;

pub const DEFAULT_OUTPUT_BYTES: usize = 131_072;
pub const MIN_OUTPUT_BYTES: usize = 4096;
pub const MAX_OUTPUT_BYTES: usize = 524_288;

/// `complete: false` reason when the budget, not GitHub, cut the result.
const BUDGET_REASON: &str = "output_budget";
/// Smallest room worth giving a cut list item's text; below it the item is dropped.
const MIN_ITEM_TEXT: usize = 64;
/// Characters below this are control characters JSON escapes.
const FIRST_PRINTABLE: u32 = 0x20;
/// Bytes of a `\uXXXX` escape.
const UNICODE_ESCAPE_BYTES: usize = 6;
/// A head-and-tail cut keeps this share of the room (numerator, denominator) for the head.
const HEAD_SHARE: (usize, usize) = (3, 4);

/// The budget a call asked for, or the default.
pub(crate) fn budget(requested: Option<u64>) -> Result<usize, ToolInvokeError> {
    let Some(requested) = requested else {
        return Ok(DEFAULT_OUTPUT_BYTES);
    };
    usize::try_from(requested)
        .ok()
        .filter(|b| (MIN_OUTPUT_BYTES..=MAX_OUTPUT_BYTES).contains(b))
        .ok_or_else(|| {
            fail(format!(
                "invalid_request: max_output_bytes must be between {MIN_OUTPUT_BYTES} and {MAX_OUTPUT_BYTES}, got {requested}"
            ))
        })
}

/// Bytes of `value` as compact JSON.
pub(crate) fn encoded_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// Bytes `c` takes inside a JSON string, as serde_json escapes it.
fn escaped_char_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if (c as u32) < FIRST_PRINTABLE => UNICODE_ESCAPE_BYTES,
        c => c.len_utf8(),
    }
}

/// Bytes of `text` inside a JSON string, without the quotes.
pub(crate) fn escaped_len(text: &str) -> usize {
    text.chars().map(escaped_char_len).sum()
}

/// How text over its room is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cut {
    /// Keep the start and the end, with a marker saying how much was left out.
    HeadTail,
    /// Keep the start only.
    Prefix,
}

/// The longest prefix of `text` whose escaped size fits `room`.
fn prefix_within(text: &str, room: usize) -> &str {
    let mut used = 0;
    for (index, c) in text.char_indices() {
        used += escaped_char_len(c);
        if used > room {
            return &text[..index];
        }
    }
    text
}

/// The longest suffix of `text` whose escaped size fits `room`.
fn suffix_within(text: &str, room: usize) -> &str {
    let mut used = 0;
    for (index, c) in text.char_indices().rev() {
        used += escaped_char_len(c);
        if used > room {
            return &text[index + c.len_utf8()..];
        }
    }
    text
}

fn marker(omitted: usize) -> String {
    format!("\n[... {omitted} bytes omitted ...]\n")
}

/// `text` cut so its escaped size fits `room` bytes. Returns the text and whether it was cut.
pub(crate) fn cut(text: &str, room: usize, how: Cut) -> (String, bool) {
    if escaped_len(text) <= room {
        return (text.to_owned(), false);
    }
    // The marker's widest form: every byte omitted.
    let widest = escaped_len(&marker(text.len()));
    if how == Cut::Prefix || room < widest * 2 {
        return (prefix_within(text, room).to_owned(), true);
    }
    let available = room - widest;
    let head = prefix_within(text, available * HEAD_SHARE.0 / HEAD_SHARE.1);
    let tail = suffix_within(&text[head.len()..], available - escaped_len(head));
    let omitted = text.len() - head.len() - tail.len();
    (format!("{head}{}{tail}", marker(omitted)), true)
}

/// The error for a budget the smallest form of a result can't fit.
pub(crate) fn too_small(minimal: usize, budget: usize) -> ToolInvokeError {
    fail(format!(
        "output_budget_too_small: the smallest form of this result is {minimal} bytes, over max_output_bytes {budget}; raise max_output_bytes (at most {MAX_OUTPUT_BYTES})"
    ))
}

fn checked(result: &Value, budget: usize) -> Result<(), ToolInvokeError> {
    match encoded_len(result) {
        size if size <= budget => Ok(()),
        size => Err(too_small(size, budget)),
    }
}

/// Mark a fitted `result` incomplete for `reason` when nothing else did. Fitting reserved
/// room for `output_budget`, which no such reason is longer than, so this can't push the
/// result over `budget`; the check is kept anyway, as an error rather than an oversized
/// reply.
pub(crate) fn mark_incomplete_after_fit(
    result: &mut Value,
    reason: &'static str,
    budget: usize,
) -> Result<(), ToolInvokeError> {
    debug_assert!(
        reason.len() <= BUDGET_REASON.len(),
        "{reason} is wider than reserved"
    );
    if result.get("complete") == Some(&Value::Bool(true)) {
        result["complete"] = Value::Bool(false);
        result["incomplete_reason"] = reason.into();
    }
    checked(result, budget)
}

/// Mark `result` incomplete for the budget, keeping a reason it already has.
fn mark_cut(result: &mut Value) {
    result["complete"] = Value::Bool(false);
    if result.get("incomplete_reason").is_none_or(Value::is_null) {
        result["incomplete_reason"] = BUDGET_REASON.into();
    }
}

/// A text field and the flag set when it is cut.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TextField<'a> {
    pub key: &'a str,
    pub flag: &'a str,
    pub how: Cut,
}

/// Fit `result` to `budget` by cutting the string at `field.key`.
pub(crate) fn fit_text(
    result: &mut Value,
    field: TextField<'_>,
    budget: usize,
) -> Result<(), ToolInvokeError> {
    if encoded_len(result) <= budget {
        return Ok(());
    }
    let text = match result[field.key].take() {
        Value::String(text) => text,
        _ => String::new(),
    };
    result[field.key] = Value::String(String::new());
    result[field.flag] = Value::Bool(true);
    mark_cut(result);
    let base = encoded_len(result);
    let room = budget
        .checked_sub(base)
        .ok_or_else(|| too_small(base, budget))?;
    result[field.key] = Value::String(cut(&text, room, field.how).0);
    checked(result, budget)
}

/// A list inside a result: where it is, the count of dropped items, and the text of an
/// item that may be cut rather than dropped.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListField<'a> {
    pub path: &'a [&'a str],
    pub omitted: &'a str,
    pub text: Option<&'a str>,
    /// Items already left out before fitting (for example past a page cap).
    pub already_omitted: usize,
}

/// Bytes of `result` with each of `fields` at its smallest (empty, all of its `count`
/// items omitted) and marked cut: the floor a result with several lists can't go below.
pub(crate) fn minimal_len(result: &Value, fields: &[(ListField<'_>, usize)]) -> usize {
    let mut probe = result.clone();
    for (field, count) in fields {
        *list_slot(&mut probe, field.path) = Value::Array(Vec::new());
        probe[field.omitted] = (field.already_omitted + count).into();
    }
    mark_cut(&mut probe);
    encoded_len(&probe)
}

/// Fit two lists into `budget`: `main` first, leaving room for `side`'s smallest form
/// plus its content up to 1/`share` of the budget; then `side` into what is left.
pub(crate) fn fit_two_lists(
    result: &mut Value,
    (main, main_items): (ListField<'_>, Vec<Value>),
    (side, side_items, share): (ListField<'_>, Vec<Value>, usize),
    budget: usize,
) -> Result<(), ToolInvokeError> {
    let main_floor = minimal_len(result, &[(main, main_items.len())]);
    let floor = minimal_len(
        result,
        &[(main, main_items.len()), (side, side_items.len())],
    );
    if floor > budget {
        return Err(too_small(floor, budget));
    }
    let side_room = encoded_len(&Value::Array(side_items.clone()))
        .min(budget / share.max(1))
        .min(budget - floor);
    fit_list(
        result,
        main,
        main_items,
        budget - (floor - main_floor) - side_room,
    )?;
    fit_list(result, side, side_items, budget)?;
    Ok(())
}

fn list_slot<'v>(result: &'v mut Value, path: &[&str]) -> &'v mut Value {
    path.iter().fold(result, |value, key| &mut value[*key])
}

/// `item` with its text cut to fit `room` bytes, or `None` when too little room is left.
fn cut_item(item: &Value, key: &str, room: usize) -> Option<Value> {
    let text = item.get(key)?.as_str()?;
    let mut cut_item = item.clone();
    cut_item[key] = Value::String(String::new());
    cut_item[format!("{key}_truncated")] = Value::Bool(true);
    let room = room.checked_sub(encoded_len(&cut_item))?;
    if room < MIN_ITEM_TEXT {
        return None;
    }
    cut_item[key] = Value::String(cut(text, room, Cut::HeadTail).0);
    Some(cut_item)
}

/// Put as many of `items` at `field.path` as fit `budget`, in order; returns how many.
/// Sets `field.omitted` to the count left out (always present) and marks a cut result
/// incomplete.
pub(crate) fn fit_list(
    result: &mut Value,
    field: ListField<'_>,
    items: Vec<Value>,
    budget: usize,
) -> Result<usize, ToolInvokeError> {
    let original_complete = result.get("complete").cloned();
    let original_reason = result.get("incomplete_reason").cloned();
    // Reserve the widest flags so filling the list can't push the result over.
    *list_slot(result, field.path) = Value::Array(Vec::new());
    result[field.omitted] = (field.already_omitted + items.len()).into();
    mark_cut(result);
    let base = encoded_len(result);
    let mut used = base;
    if used > budget {
        return Err(too_small(base, budget));
    }
    let total = items.len();
    let mut kept = Vec::new();
    let mut text_cut = false;
    for item in items {
        let comma = usize::from(!kept.is_empty());
        let size = encoded_len(&item) + comma;
        if used + size <= budget {
            used += size;
            kept.push(item);
            continue;
        }
        let room = budget - used - comma.min(budget - used);
        if let Some(item) = field.text.and_then(|key| cut_item(&item, key, room)) {
            kept.push(item);
            text_cut = true;
        }
        break;
    }
    let included = kept.len();
    let omitted = field.already_omitted + total - included;
    *list_slot(result, field.path) = Value::Array(kept);
    result[field.omitted] = omitted.into();
    if omitted == 0 && !text_cut {
        restore(result, "complete", original_complete);
        restore(result, "incomplete_reason", original_reason);
    }
    checked(result, budget)?;
    Ok(included)
}

fn restore(result: &mut Value, key: &str, original: Option<Value>) {
    match (result.as_object_mut(), original) {
        (Some(object), Some(value)) => {
            object.insert(key.to_owned(), value);
        }
        (Some(object), None) => {
            object.remove(key);
        }
        (None, _) => {}
    }
}

#[cfg(test)]
mod tests;
