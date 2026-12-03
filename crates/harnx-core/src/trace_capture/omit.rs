//! Dropping whole elements when cutting strings to the floor isn't enough.
//!
//! Sizes are worked out arithmetically from each element's size with its
//! strings at the floor, so dropping stays linear in the value's size.

use serde_json::Value;

use super::leaves::{cut_savings, serialized_str_len, visit_element, visit_part, Visitor, FLOOR};
use super::shrink::fit_by_cutting;
use super::{serialized_len, ShrinkPolicy, Shrunk};

// qual:allow(iosp) — the policy picks what to drop, then the remaining strings are fitted.
pub(super) fn omit_and_fit(mut value: Value, policy: ShrinkPolicy, budget: usize) -> Shrunk {
    let omitted = match (policy, &mut value) {
        (ShrinkPolicy::InputMessages, Value::Array(messages)) => {
            drop_oldest_messages(messages, budget)
        }
        (ShrinkPolicy::OutputMessages, Value::Array(messages)) => {
            drop_trailing_parts(messages, budget)
        }
        (_, Value::Array(items)) => drop_trailing_items(items, policy, budget),
        _ => 0,
    };
    let len = serialized_len(&value);
    if let Some((json, _)) = fit_by_cutting(&mut value, policy, budget, len) {
        return Shrunk::new(json, true, omitted);
    }
    // Only identity fields too large for the budget get here.
    let remaining = match (policy, &value) {
        (ShrinkPolicy::OutputMessages, Value::Array(messages)) => {
            messages.iter().map(part_count).sum()
        }
        (_, Value::Array(items)) => items.len() as u64,
        _ => 0,
    };
    Shrunk::new("[]".to_owned(), true, omitted + remaining)
}

/// Serialized size of `element` once its payload strings are cut to the floor.
// qual:allow(iosp) — sums the savings the visitor reports.
fn floor_len(element: &mut Value, visit: impl FnOnce(&mut Value, &mut Visitor<'_>)) -> usize {
    let mut saved = 0;
    visit(element, &mut |text| {
        saved += cut_savings(text, FLOOR, serialized_str_len(text));
    });
    serialized_len(element) - saved
}

/// Serialized size of an array whose `count` elements total `sum` bytes.
fn array_len(sum: usize, count: usize) -> usize {
    2 + sum + count.saturating_sub(1)
}

fn drop_oldest_messages(messages: &mut Vec<Value>, budget: usize) -> u64 {
    let sizes: Vec<usize> = messages
        .iter_mut()
        .map(|message| {
            floor_len(message, |m, f| {
                visit_element(m, ShrinkPolicy::InputMessages, f)
            })
        })
        .collect();
    let mut sum: usize = sizes.iter().sum();
    let mut start = 0;
    while start < messages.len() && array_len(sum, messages.len() - start) > budget {
        let end = exchange_end(messages, start);
        sum -= sizes[start..end].iter().sum::<usize>();
        start = end;
    }
    messages.drain(..start);
    start as u64
}

/// End (exclusive) of the group starting at `start`: an assistant message
/// with `tool_call` parts takes the `tool` messages right after it along.
fn exchange_end(messages: &[Value], start: usize) -> usize {
    let mut end = start + 1;
    if has_role(&messages[start], "assistant") && has_tool_call(&messages[start]) {
        while end < messages.len() && has_role(&messages[end], "tool") {
            end += 1;
        }
    }
    end
}

fn has_role(message: &Value, role: &str) -> bool {
    message.get("role").and_then(Value::as_str) == Some(role)
}

fn has_tool_call(message: &Value) -> bool {
    message
        .get("parts")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|part| part.get("type").and_then(Value::as_str) == Some("tool_call"))
        })
}

fn drop_trailing_items(items: &mut Vec<Value>, policy: ShrinkPolicy, budget: usize) -> u64 {
    let sizes: Vec<usize> = items
        .iter_mut()
        .map(|item| floor_len(item, |i, f| visit_element(i, policy, f)))
        .collect();
    let mut sum: usize = sizes.iter().sum();
    let mut kept = items.len();
    while kept > 0 && array_len(sum, kept) > budget {
        kept -= 1;
        sum -= sizes[kept];
    }
    let omitted = items.len() - kept;
    items.truncate(kept);
    omitted as u64
}

fn part_count(message: &Value) -> u64 {
    message
        .get("parts")
        .and_then(Value::as_array)
        .map_or(0, |parts| parts.len() as u64)
}

fn drop_trailing_parts(messages: &mut [Value], budget: usize) -> u64 {
    let mut layouts = Vec::with_capacity(messages.len());
    for message in messages.iter_mut() {
        layouts.push(parts_layout(message));
    }
    let message_len = |(other, sizes): &(usize, Vec<usize>), kept: usize| {
        other + array_len(sizes[..kept].iter().sum(), kept)
    };
    let mut kept: Vec<usize> = layouts.iter().map(|(_, sizes)| sizes.len()).collect();
    let mut total = array_len(
        layouts
            .iter()
            .zip(&kept)
            .map(|(layout, &k)| message_len(layout, k))
            .sum(),
        messages.len(),
    );
    let mut omitted = 0;
    for index in (0..messages.len()).rev() {
        let sizes = &layouts[index].1;
        while total > budget && kept[index] > 0 {
            kept[index] -= 1;
            total -= sizes[kept[index]] + usize::from(kept[index] > 0);
            omitted += 1;
        }
    }
    for (message, kept) in messages.iter_mut().zip(kept) {
        if let Some(parts) = message.get_mut("parts").and_then(Value::as_array_mut) {
            parts.truncate(kept);
        }
    }
    omitted
}

/// Bytes of a message outside its `parts` array, and the floor size of each
/// part. A message without a `parts` array has no droppable parts.
fn parts_layout(message: &mut Value) -> (usize, Vec<usize>) {
    let total = serialized_len(message);
    let Some(parts) = message.get_mut("parts").and_then(Value::as_array_mut) else {
        return (total, Vec::new());
    };
    let parts_len = array_len(parts.iter().map(serialized_len).sum(), parts.len());
    let sizes = parts
        .iter_mut()
        .map(|part| floor_len(part, visit_part))
        .collect();
    (total - parts_len, sizes)
}
